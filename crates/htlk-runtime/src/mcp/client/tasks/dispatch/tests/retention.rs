use super::*;

#[test]
fn remote_clock_skew_cannot_revive_an_expired_task_or_extend_its_grant() {
    actix::System::new().block_on(async {
    let client = local_client();
    let session = open(&client).await;
    for (year, remaining) in [(2000, 0), (2099, 2500)] {
        let raw = format!(
            r#"{{"taskId":"private","createdAt":"{year}-01-01T00:00:00Z","lastUpdatedAt":"{year}-01-01T00:00:00Z","ttl":2500,"status":"working"}}"#
        );
        let state = McpTaskState::from_document(doc(&raw), &Limits::default()).unwrap();
        let resumed = session.resume_remote_task(state, Some(5000));
        if remaining == 0 {
            assert_eq!(resumed.unwrap_err(), McpTaskError::Expired);
            continue;
        }
        let task = resumed.unwrap();
        let summary = format!("{task:?}");
        assert!(summary.contains("epoch") && !summary.contains("private"));
        assert_eq!(
            task.expires,
            Some(task.observed + Duration::from_millis(remaining))
        );
    }
    client.shutdown().await.unwrap();
    });
}

#[test]
fn inventory_counts_every_result_byte_across_empty_pages_and_opaque_cursors() {
    actix::System::new().block_on(async {
        let client = local_client();
        let session = open(&client).await;
        let first = format!(r#"{{"tasks":[],"nextCursor":"{}"}}"#, "private".repeat(24));
        let total = first.len()
            + r#"{"tasks":[],"nextCursor":"","_meta":{"note":"opaque"}}"#.len()
            + r#"{"tasks":[]}"#.len();
        for (bytes, complete) in [(total - 1, false), (total, true)] {
            let limits = McpTaskLimits::new(4096, 5000, 3, 4, bytes, 10).unwrap();
            let inventory = session
                .list_remote_tasks(limits, Arc::new(McpCancellation::new()))
                .await
                .unwrap();
            assert_eq!(inventory.complete, complete);
            assert_eq!(inventory.stop, (!complete).then_some(McpTaskError::Limit));
            let page = inventory.last_reply.unwrap().value.unwrap().unwrap();
            assert!(page.next_cursor.is_none());
            assert!(page.tasks.is_empty());
        }
        let limits = McpTaskLimits::new(4096, 5000, 1, 4, 4096, 10).unwrap();
        let page = session
            .task_list_page(None, limits, Arc::new(McpCancellation::new()))
            .await
            .unwrap();
        let summary = format!("{:?}", page.value.unwrap().unwrap());
        assert!(summary.contains("has_next: true") && !summary.contains("private"));
        client.shutdown().await.unwrap();
    });
}
