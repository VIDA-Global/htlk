use super::*;

#[actix::test]
async fn nested_reservations_release_each_ancestor_slot_once_without_refunding_calls() {
    let (runtime, lease, scope) = step::tests::nested_wait().await;
    let root = step::tests::root_state(&runtime, &lease).await;
    let parent = &root.nodes[&"parent".parse::<crate::Identifier>().unwrap()];
    let node = &scope.nodes[&"review".parse::<crate::Identifier>().unwrap()];
    let keys = [
        "run".to_owned(),
        format!("scope:{}", root.id),
        format!("node:{}", parent.key.id),
        format!("scope:{}", scope.id),
        format!("node:{}", node.key.id),
    ];
    let attempt = AttemptId::new(node.key.id.parse().unwrap(), 1, &runtime.config.limits)
        .unwrap()
        .to_string();
    let writes = reserve(&runtime, &lease, &scope, node, &attempt)
        .await
        .unwrap();
    step::commit(&runtime, &lease, "reserve".into(), writes, None)
        .await
        .unwrap();
    let check = async |active| {
        for id in &keys {
            let item = runtime
                .store
                .record(lease.run_id(), &key(RecordFamily::Usage, id))
                .await
                .unwrap();
            assert_eq!(number(&item.payload, "calls_spent").unwrap(), 1);
            assert_eq!(
                number(&item.payload, "concurrency_reserved").unwrap(),
                active
            );
        }
    };
    check(1).await;
    let blocked = reserve(&runtime, &lease, &scope, node, "another").await;
    assert_eq!(blocked.err().unwrap().code(), FailureCode::Budget);
    let writes = release(&runtime, &lease, &attempt).await.unwrap();
    step::commit(&runtime, &lease, "release".into(), writes, None)
        .await
        .unwrap();
    assert!(
        release(&runtime, &lease, &attempt)
            .await
            .unwrap()
            .is_empty()
    );
    check(0).await;
}
