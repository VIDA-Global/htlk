use super::*;

fn descriptor() -> JsonDocument {
    JsonDocument::new(br#"{"routing":"private"}"#, &Limits::default()).unwrap()
}

#[actix::test]
async fn one_reservation_supports_one_host_claim_and_one_matching_native_intent() {
    let r = Run::new(|_| {}).await;
    let id = r.sample().await.unwrap().id;
    let host = || {
        r.db.claim_mcp_host_operation(&r.owner, id, SecurityLabels::default(), descriptor(), 6)
    };
    let native = |claim| r.db.claim_mcp_native_operation(&r.owner, id, claim, 7);
    let evidence = || r.db.mcp_host_work_evidence(&r.owner, id);
    assert!(evidence().await.unwrap().1.is_none());
    assert_eq!(host().await, Err(StoreError::Terminal));
    assert_eq!(native(id).await, Err(StoreError::Fenced));
    r.db.begin_mcp_work(&r.owner, id, 8, 4, 4).await.unwrap();
    assert_eq!(native(id).await, Err(StoreError::Missing));
    let claim = host().await.unwrap();
    assert_eq!(host().await, Err(StoreError::Conflict));
    assert_eq!(native(id).await, Err(StoreError::Fenced));
    let before = evidence().await.unwrap().1.unwrap();
    assert_eq!(before.claim_id, claim);
    assert_eq!(&before.descriptor, descriptor().value());
    assert!(before.native_outcome.is_none());
    let retain = |value, labels| {
        r.db.retain_mcp_native_outcome(&r.owner, id, value, labels, 9)
    };
    let result = Value::Text("observed".into());
    assert_eq!(
        retain(result.clone(), SecurityLabels::default()).await,
        Err(StoreError::Missing)
    );
    native(claim).await.unwrap();
    assert_eq!(native(claim).await, Err(StoreError::Conflict));
    for _ in 0..2 {
        retain(result.clone(), SecurityLabels::default())
            .await
            .unwrap();
    }
    let (record, observed) = evidence().await.unwrap();
    assert_eq!(observed.unwrap().native_outcome, Some(result));
    let labels = SecurityLabels::new(vec!["conflict".into()], &Limits::default()).unwrap();
    assert_eq!(retain(Value::Null, labels).await, Err(StoreError::Conflict));
    let (after, observed) = evidence().await.unwrap();
    assert_eq!(after.labels, record.labels);
    assert_eq!(after.revision, record.revision);
    assert_eq!(
        observed.unwrap().native_outcome,
        Some(Value::Text("observed".into()))
    );
    let usage =
        r.db.record(
            &r.origin.run_id,
            &RecordKey {
                family: RecordFamily::Usage,
                id: "run".into(),
            },
        )
        .await
        .unwrap();
    let Value::Map(fields) = usage.payload else {
        panic!()
    };
    assert_eq!(fields.get("calls_spent"), Some(&Value::Integer(2)));
    assert_eq!(fields.get("concurrency_reserved"), Some(&Value::Integer(2)));
}

#[actix::test]
async fn damaged_claim_cannot_authorize_native_dispatch_or_appear_as_missing() {
    let r = Run::new(|_| {}).await;
    let id = r.sample().await.unwrap().id;
    r.db.begin_mcp_work(&r.owner, id, 5, 4, 4).await.unwrap();
    let claim =
        r.db.claim_mcp_host_operation(&r.owner, id, SecurityLabels::default(), descriptor(), 6)
            .await
            .unwrap();
    for payload in [
        Value::Null,
        Value::Array(vec![Value::Text(claim.to_string())]),
        Value::Array(vec![
            Value::Text(id.to_string()),
            descriptor().value().clone(),
        ]),
    ] {
        let bytes = cbor::encode(&payload, &Limits::default()).unwrap();
        r.db.connection
            .call(move |db| {
                db.execute(
                    "UPDATE mcp_events SET payload=?1 WHERE kind='host_operation_claim'",
                    params![bytes],
                )
            })
            .await
            .unwrap();
        assert!(matches!(
            r.db.mcp_host_work_evidence(&r.owner, id).await,
            Err(StoreError::Corrupt)
        ));
        assert_eq!(
            r.db.claim_mcp_native_operation(&r.owner, id, claim, 7)
                .await,
            Err(StoreError::Corrupt)
        );
    }
}
