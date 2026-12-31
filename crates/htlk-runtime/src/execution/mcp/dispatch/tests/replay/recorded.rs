use super::*;

async fn save(call: &Call<'_>, id: &str, payload: Value) {
    let reservation = object([
        ("state", Value::Text("outstanding".into())),
        ("usage_keys", Value::Array(vec![])),
    ])
    .unwrap();
    step::commit(
        call.runtime,
        call.lease,
        "save".into(),
        vec![
            insert(RecordFamily::Reservation, id, reservation, false),
            insert(RecordFamily::Response, id, payload, true),
        ],
        None,
    )
    .await
    .unwrap();
}

fn dispatched(call: &Call<'_>, saved: i64) -> StoredRecord {
    let mut attempt = prepared(call).attempt;
    let arguments = object([("key", Value::Integer(7))]).unwrap();
    let dedup = object([
        ("mechanism", Value::Text("argument".into())),
        ("name", Value::Text("key".into())),
        ("value", Value::Integer(saved)),
    ])
    .unwrap();
    attempt.payload = object([
        ("params", object([("arguments", arguments)]).unwrap()),
        ("deduplication", dedup),
        ("number", Value::Integer(1)),
        (
            "result_policy",
            result_policy_value(call.binding, &call.runtime.config.limits).unwrap(),
        ),
    ])
    .unwrap();
    attempt.final_record = true;
    attempt
}

#[actix::test]
async fn recorded_delivery_and_reverified_argument_jointly_control_retry_and_reservation() {
    use McpDelivery::*;
    for (delivery, saved, safe) in [
        (PossiblySent, 7, true),
        (PossiblySent, 8, false),
        (NotSent, 8, true),
        (ResponseReceived, 8, false),
    ] {
        let (mut runtime, _, lease, _) = step::tests::waiting_run().await;
        Arc::get_mut(&mut runtime).unwrap().mcp = Some(Arc::new(Adapter));
        let scope = step::tests::root_state(&runtime, &lease).await;
        let binding = test_tool(&runtime.config.limits);
        let record = &scope.nodes[&"review".parse::<crate::Identifier>().unwrap()];
        let mut call = action(&runtime, &lease, &scope, record, &binding);
        let node = retry_node(call.binding_id, call.node);
        call.node = &node;
        let attempt = dispatched(&call, saved);
        let id = &attempt.key.id;
        let response = object([
            ("delivery", Value::Text(delivery.as_str().into())),
            (
                "failure_code",
                Value::Text(FailureCode::McpTransport.to_string()),
            ),
            ("influence_labels", Value::Array(vec![])),
        ])
        .unwrap();
        save(&call, id, response).await;
        call.response_sequence = Some(
            runtime
                .store
                .run_header(lease.run_id())
                .await
                .unwrap()
                .sequence,
        );
        let apply = || call.recorded(id, &attempt, McpPolicy::default());
        assert!(apply().await.unwrap());
        let reservation = runtime
            .store
            .record(lease.run_id(), &key(RecordFamily::Reservation, id))
            .await
            .unwrap();
        assert_eq!(reservation.final_record, delivery != PossiblySent);
        if reservation.final_record {
            assert_eq!(string(&reservation.payload, "state").unwrap(), "released");
            assert_eq!(
                runtime
                    .store
                    .record(lease.run_id(), &record.key)
                    .await
                    .unwrap(),
                *record
            );
            assert!(apply().await.unwrap());
        }
        check_decision(&call, id, safe, delivery).await;
    }
}

async fn check_decision(call: &Call<'_>, id: &str, safe: bool, delivery: McpDelivery) {
    let decision = key(RecordFamily::Observation, format!("{id}:decision"));
    let Call { runtime, lease, .. } = *call;
    let saved = runtime
        .store
        .record(lease.run_id(), &decision)
        .await
        .unwrap();
    assert_eq!(
        field(&saved.payload, "replay_authorized").unwrap(),
        &Value::Bool(safe)
    );
    let expected = if !safe && delivery == McpDelivery::PossiblySent {
        FailureCode::EffectUncertain
    } else {
        FailureCode::McpTransport
    };
    assert_eq!(
        string(&saved.payload, "failure_code").unwrap(),
        expected.to_string()
    );
}

#[actix::test]
async fn normalization_requires_saved_wire_digest_and_original_binding_policy_after_release() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let scope = step::tests::root_state(&runtime, &lease).await;
    let binding = test_tool(&runtime.config.limits);
    let record = &scope.nodes[&"review".parse::<crate::Identifier>().unwrap()];
    let call = action(&runtime, &lease, &scope, record, &binding);
    let attempt = dispatched(&call, 7);
    let id = &attempt.key.id;
    let raw = br#"{ "content":[] }"#;
    let response = object([
        (
            "delivery",
            Value::Text(McpDelivery::ResponseReceived.as_str().into()),
        ),
        ("raw", Value::Bytes(raw.to_vec())),
        ("raw_digest", Value::Text(hash_bytes(raw).to_string())),
        (
            "influence_labels",
            Value::Array(vec![Value::Text("wire".into())]),
        ),
    ])
    .unwrap();
    save(&call, id, response).await;
    let apply = || call.recorded(id, &attempt, McpPolicy::default());
    assert!(apply().await.unwrap());
    let mut changed = attempt.clone();
    changed.payload = replace(&attempt.payload, [("result_policy", Value::Null)]).unwrap();
    let err = call
        .recorded(id, &changed, McpPolicy::default())
        .await
        .unwrap_err();
    assert_eq!(err.code(), FailureCode::Digest);
    let evidence = key(RecordFamily::Observation, evidence::record_id(id));
    assert!(matches!(
        runtime.store.record(lease.run_id(), &evidence).await,
        Err(StoreError::Missing)
    ));
    assert!(apply().await.unwrap());
    let saved = runtime
        .store
        .record(lease.run_id(), &evidence)
        .await
        .unwrap();
    assert!(saved.final_record);
    let normalized = field(&saved.payload, "normalization").unwrap();
    assert_eq!(digest(normalized, "raw_digest").unwrap(), hash_bytes(raw));
    assert_eq!(field(&saved.payload, "failure_code").unwrap(), &Value::Null);
    assert_eq!(
        field(&saved.payload, "influence_labels").unwrap(),
        &Value::Array(vec![Value::Text("wire".into())])
    );
}
