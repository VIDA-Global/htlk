use super::*;

#[actix::test]
async fn claimed_parent_cannot_be_replaced_or_borrowed_by_another_session() {
    let r = Run::new(|_| {}).await;
    let parent = r.sample().await.unwrap();
    let child = |id| r.request(id, "sampling/createMessage");
    let receive = |parent, origin, req| {
        r.db.receive_mcp_child_interaction(&r.owner, origin, Some(parent), req)
    };
    let origin = || Some(r.origin.clone());
    let proposed =
        r.db.mcp_interaction_id(r.session, &crate::mcp::client::McpRequestId::Integer(2))
            .unwrap();
    assert_eq!(
        receive(proposed, origin(), child(2)).await.unwrap_err(),
        StoreError::Invalid
    );
    r.db.begin_mcp_work(&r.owner, parent.id, 5, 8, 8)
        .await
        .unwrap();
    let descriptor = JsonDocument::new(b"{}", &Limits::default()).unwrap();
    r.db.claim_mcp_host_operation(&r.owner, parent.id, parent.labels, descriptor, 6)
        .await
        .unwrap();
    let other =
        r.db.open_mcp_epoch(&r.owner, hash_bytes(b"server"), 7)
            .await
            .unwrap();
    let foreign = McpInteractionIngress {
        session: other.id,
        ..child(2)
    };
    assert_eq!(
        receive(parent.id, origin(), foreign).await.unwrap_err(),
        StoreError::Fenced
    );
    assert_eq!(
        receive(parent.id, None, r.request(2, "roots/list"))
            .await
            .unwrap_err(),
        StoreError::Fenced
    );
    let saved = receive(parent.id, origin(), child(2)).await.unwrap();
    assert_eq!(saved.id, proposed);
    assert_eq!(
        receive(hash_bytes(b"wrong"), origin(), child(2))
            .await
            .unwrap_err(),
        StoreError::IdempotencyConflict
    );
    r.db.cancel_mcp_work(&r.owner, parent.id, 8).await.unwrap();
    assert_eq!(
        receive(parent.id, origin(), child(3)).await.unwrap_err(),
        StoreError::Fenced
    );
    assert_eq!(
        receive(parent.id, origin(), child(2)).await.unwrap().id,
        saved.id
    );
}

#[actix::test]
async fn host_ingress_checks_durable_time_and_exact_encoded_label_capacity() {
    let mut r = Run::new(|_| {}).await;
    let owner =
        r.db.acquire_mcp_owner(r.owner.host(), "host", 1, 100)
            .await
            .unwrap();
    let session =
        r.db.open_mcp_epoch(&owner, hash_bytes(b"server"), 10)
            .await
            .unwrap()
            .id;
    r.db.config.limits.max_document_bytes = 8192;
    let request = |len, deadline_ms| McpInteractionIngress {
        session,
        deadline_ms,
        labels: SecurityLabels::new(vec!["x".repeat(len)], &Limits::default()).unwrap(),
        ..r.request(1, "roots/list")
    };
    assert_eq!(
        r.db.receive_run_mcp_interaction(&owner, None, request(1, 20))
            .await
            .unwrap_err(),
        StoreError::Invalid
    );
    let receive = |req| r.db.receive_mcp_interaction(&owner, req);
    assert_eq!(
        receive(request(1, 10)).await.unwrap_err(),
        StoreError::Deadline(FailureCode::Timeout)
    );
    assert_eq!(
        receive(request(1021, 20)).await.unwrap_err(),
        StoreError::Invalid
    );
    let accepted = receive(request(1020, 20)).await.unwrap();
    assert_eq!(accepted.labels.as_slice(), ["x".repeat(1020)]);
    assert_eq!(accepted.revision, 1);
}

#[actix::test]
async fn invalid_callback_envelopes_do_not_occupy_an_epoch_request_id() {
    let r = Run::new(|_| {}).await;
    let receive = |req| {
        r.db.receive_run_mcp_interaction(&r.owner, Some(r.origin.clone()), req)
    };
    for raw in [
        r#"{"id":1,"method":"roots/list"}"#,
        r#"{"id":1,"jsonrpc":"2.0","method":false}"#,
        r#"{"id":1,"jsonrpc":"2.0","method":"roots/list","result":null}"#,
        r#"{"id":1,"jsonrpc":"2.0","method":"roots/list","error":null}"#,
        r#"{"id":1,"jsonrpc":"2.0","method":"roots/list","params":[]}"#,
    ] {
        let mut req = r.request(1, "roots/list");
        req.request = raw.as_bytes().to_vec();
        assert_eq!(receive(req).await.unwrap_err(), StoreError::Invalid);
    }
    for maximum_records in [0, usize::MAX] {
        let req = McpInteractionIngress {
            maximum_records,
            ..r.request(1, "roots/list")
        };
        assert_eq!(receive(req).await.unwrap_err(), StoreError::Invalid);
    }
    let mut large = r.request(1, "roots/list");
    large
        .request
        .resize(Limits::default().max_document_bytes / 8 + 1, b' ');
    assert_eq!(receive(large).await.unwrap_err(), StoreError::Invalid);
    let roots = receive(r.request(1, "roots/list")).await.unwrap();
    let replay =
        r.db.receive_run_mcp_interaction(&r.owner, None, r.request(1, "roots/list"))
            .await;
    assert_eq!(replay.unwrap_err(), StoreError::IdempotencyConflict);
    r.db.begin_mcp_work(&r.owner, roots.id, 5, 8, 8)
        .await
        .unwrap();
    r.db.validate_run_mcp_interactions(&r.origin.run_id)
        .await
        .unwrap();
}

#[actix::test]
async fn final_parent_cannot_lend_its_active_payload_to_a_nested_callback() {
    let limits = &Limits::default();
    let root = seed("callbacks").root_scope;
    let parent = InvocationId::new(root, &"parent".parse().unwrap(), limits).unwrap();
    let child = ScopeInstanceId::child(parent, limits).unwrap();
    for closed in [false, true] {
        let r = Run::in_scope(limits.clone(), child, |rows| {
            let mut outer = rows[1].clone();
            outer.key.id = parent.to_string();
            outer.final_record = closed;
            edit(&mut outer, "deadline_ms", Value::Integer(42));
            let mut scope = rows[0].clone();
            scope.key.id = child.to_string();
            edit(
                &mut scope,
                "parent_invocation",
                Value::Text(parent.to_string()),
            );
            edit(
                &mut rows[1],
                "scope_instance_id",
                Value::Text(child.to_string()),
            );
            rows.extend([outer, scope]);
        })
        .await;
        let result = r.sample().await;
        if closed {
            assert_eq!(result.unwrap_err(), StoreError::Corrupt);
            let (ids, labels) =
                r.db.run_client_metadata(&r.origin.run_id, None, None)
                    .await
                    .unwrap();
            assert!(ids.is_empty() && labels.as_slice().is_empty());
        } else {
            assert_eq!(result.unwrap().deadline_ms, 42);
        }
    }
}

#[actix::test]
async fn ancestry_cycles_cannot_commit_a_callback_or_its_labels() {
    for parent in [Value::Integer(1), Value::Null] {
        let r = Run::new(|rows| {
            let cycle = Value::Text(rows[1].key.id.clone());
            edit(
                &mut rows[0],
                "parent_invocation",
                if parent == Value::Null {
                    cycle
                } else {
                    parent
                },
            );
        })
        .await;
        assert_eq!(r.sample().await.unwrap_err(), StoreError::Corrupt);
        let (ids, labels) =
            r.db.run_client_metadata(&r.origin.run_id, None, None)
                .await
                .unwrap();
        assert!(ids.is_empty() && labels.as_slice().is_empty());
    }
}
