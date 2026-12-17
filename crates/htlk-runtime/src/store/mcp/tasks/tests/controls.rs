use super::*;

#[actix::test]
async fn repeated_input_requests_preserve_revision_time_and_original_expiry() {
    let f = Fixture::new().await;
    let task = f.task(1).await;
    let set = |required, now| {
        f.store
            .set_mcp_received_task_input(&f.owner, f.source, task.task_id(), required, now)
    };
    let mut previous = task.clone();
    for (required, at, status) in [
        (true, 20, McpReceivedTaskStatus::InputRequired),
        (false, 30, McpReceivedTaskStatus::Working),
    ] {
        let next = set(required, at).await.unwrap();
        assert_eq!(next.status(), status);
        assert_eq!(next.updated_ms, at);
        assert_eq!(next.revision, previous.revision + 1);
        let repeated = set(required, at + 1).await.unwrap();
        assert_eq!(repeated.revision, next.revision);
        assert_eq!(repeated.updated_ms, at);
        assert_eq!(repeated.expires_ms, task.expires_ms);
        previous = repeated;
    }
    assert!(matches!(
        set(true, task.expires_ms).await,
        Err(StoreError::Expired)
    ));
}

#[actix::test]
async fn page_capacity_includes_every_live_task_even_without_result_payloads() {
    let mut f = Fixture::new().await;
    f.store.config.limits.max_document_bytes = 3071;
    let mut ids = Vec::new();
    for n in 1..=3 {
        let id = f.receive(n, "elicitation/create").await;
        ids.push(f.create_with_capacity(id, 3).await.unwrap().task_id);
    }
    let page = async |f: &Fixture, count| {
        f.store
            .mcp_received_tasks(&f.owner, f.source, None, count, 20)
            .await
    };
    assert!(matches!(page(&f, 3).await, Err(StoreError::Invalid)));
    let one = page(&f, 1).await.unwrap();
    assert_eq!(one.tasks.len(), 1);
    assert_eq!(one.next_cursor.as_deref(), Some(one.tasks[0].task_id()));
    f.store.config.limits.max_document_bytes += 1;
    let all = page(&f, 3).await.unwrap();
    assert!(all.next_cursor.is_none());
    ids.sort();
    assert_eq!(
        all.tasks
            .iter()
            .map(McpReceivedTask::task_id)
            .collect::<Vec<_>>(),
        ids
    );
}
