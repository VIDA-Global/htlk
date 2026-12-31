use super::*;

#[actix::test]
async fn a_scope_cannot_claim_an_unknown_use_or_a_non_mounting_node() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let mut scope_record = step::tests::root_state(&runtime, &lease).await.record;
    let root = field(&scope_record.payload, "definition_digest")
        .unwrap()
        .clone();
    let tag = |name: &str| Value::Text(name.into());
    for parts in [
        vec![tag("node")],
        vec![tag("root"), root.clone(), tag("review")],
        vec![tag("node"), root.clone(), tag("review")],
        vec![tag("node"), root, tag("missing")],
        vec![
            tag("node"),
            tag(&Digest::from_bytes([1; 32]).to_string()),
            tag("review"),
        ],
    ] {
        scope_record.payload =
            replace(&scope_record.payload, [("scope_use", Value::Array(parts))]).unwrap();
        let mut roots = BTreeSet::new();
        assert!(scope(&runtime, &scope_record, &mut roots).await.is_err());
        assert!(roots.is_empty());
    }
}

#[actix::test]
async fn scope_status_and_admission_must_agree_with_the_checkpoint_and_finality() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let original = control::all(&runtime, &lease, RecordFamily::Scope)
        .await
        .unwrap()
        .remove(0);
    for (status, final_record, admitted) in [
        ("unknown", false, false),
        ("active", true, true),
        ("active", false, true),
        ("pending", false, true),
        ("succeeded", false, false),
        ("succeeded", true, false),
        ("cancelled", true, true),
    ] {
        let payload = replace(
            &original.payload,
            [
                ("status", Value::Text(status.into())),
                (
                    "admitted_at_ms",
                    if admitted {
                        Value::Integer(1000)
                    } else {
                        Value::Null
                    },
                ),
                ("input_checkpoint", Value::Null),
            ],
        )
        .unwrap();
        let candidate = StoredRecord {
            payload,
            final_record,
            ..original.clone()
        };
        let mut retained = BTreeSet::new();
        let error = scope(&runtime, &candidate, &mut retained)
            .await
            .err()
            .unwrap();
        assert_eq!(error.code(), FailureCode::Digest, "{status}");
        assert!(retained.is_empty());
    }
    let mut retained = BTreeSet::new();
    scope(&runtime, &original, &mut retained).await.unwrap();
    assert_eq!(retained.len(), 1);
}

#[actix::test]
async fn invocation_origin_is_checked_before_any_input_becomes_a_retention_root() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let mut recovery = Recovery::load(&runtime, &lease, header.fence, header.root_scope)
        .await
        .unwrap();
    recovery.validate_origins().await.unwrap();
    let original = recovery
        .invocations
        .values()
        .find(|node| string(&node.payload, "local_id").unwrap() == "review")
        .unwrap();
    let mut digests = NodeDigests::new();
    invocation(
        &runtime,
        &recovery.definitions,
        &mut digests,
        original,
        &mut BTreeSet::new(),
    )
    .await
    .unwrap();
    assert_eq!(digests.len(), 1);
    for field in [
        "key",
        "origin_executable",
        "definition_digest",
        "local_id",
        "input_checkpoint",
    ] {
        let mut candidate = original.clone();
        match field {
            "key" => candidate.key.id = "other".into(),
            "local_id" => {
                candidate.payload =
                    replace(&original.payload, [(field, Value::Text("consume".into()))]).unwrap()
            },
            "input_checkpoint" => {
                candidate.payload = replace(&original.payload, [(field, Value::Null)]).unwrap()
            },
            _ => {
                candidate.payload = replace(
                    &original.payload,
                    [(field, Value::Text(Digest::from_bytes([8; 32]).to_string()))],
                )
                .unwrap()
            },
        }
        let mut retained = BTreeSet::new();
        let error = invocation(
            &runtime,
            &recovery.definitions,
            &mut digests,
            &candidate,
            &mut retained,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), FailureCode::Digest, "{field}");
        assert!(retained.is_empty());
    }
    validate(&runtime, &lease).await.unwrap();
}
