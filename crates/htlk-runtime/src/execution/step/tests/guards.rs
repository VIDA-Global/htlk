use super::*;

#[actix::test]
async fn stored_guard_causes_distinguish_legacy_omission_from_unreadable_locations() {
    let (runtime, _, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let review = "review".parse::<Identifier>().unwrap();
    let invocation = scope.nodes[&review].key.id.clone();
    let cause = object([
        ("invocation_id", Value::Text(invocation.clone())),
        ("code", Value::Text("E_POLICY".into())),
        ("location", Value::Text("/a~1b/~0".into())),
    ])
    .unwrap();
    let baseline = object([
        ("value", Value::Bool(false)),
        ("influence_labels", Value::Array(vec![])),
    ])
    .unwrap();
    let bad = replace(&cause, [("location", Value::Integer(42))]).unwrap();
    let cases = [
        None,
        Some(Value::Array(vec![cause])),
        Some(Value::Null),
        Some(Value::Array(vec![bad])),
        Some(Value::Array(vec![Value::Null])),
    ];
    for (i, causes) in cases.into_iter().enumerate() {
        let id = format!("stored-guard:{i}");
        let payload = match causes {
            None => baseline.clone(),
            Some(value) => replace(&baseline, [("causes", value)]).unwrap(),
        };
        let write = insert(RecordFamily::Guard, &id, payload, true);
        commit(&runtime, &lease, id.clone(), vec![write], None)
            .await
            .unwrap();
        let site = ExpressionSite::NodeGuard(review.clone());
        let result = guard(&runtime, &lease, &scope, site, id).await;
        if i >= 2 {
            assert_eq!(result.err().unwrap().code(), FailureCode::Invariant);
            continue;
        }
        let (guard, write) = result.unwrap();
        assert!(write.is_none());
        assert!(matches!(guard.state, GuardState::Value(false)));
        assert_eq!(guard.causes.len(), i);
        if let Some(cause) = guard.causes.first() {
            assert_eq!(cause.invocation.to_string(), invocation);
            assert_eq!(cause.code, FailureCode::Policy);
            assert_eq!(cause.location.as_ref().unwrap().to_string(), "/a~1b/~0");
        }
    }
}
