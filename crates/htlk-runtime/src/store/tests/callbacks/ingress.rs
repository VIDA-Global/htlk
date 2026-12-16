use super::*;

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
async fn ancestry_cycles_cannot_commit_a_callback_or_its_labels() {
    for parent in [Value::Integer(1), Value::Null] {
        let r = Run::new(|rows| {
            let cycle = Value::Text(rows[1].key.id.clone());
            edit(
                &mut rows[0],
                "parent_invocation",
                if parent == Value::Null { cycle } else { parent },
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
