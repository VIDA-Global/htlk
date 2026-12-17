use super::*;

fn request(id: &str, task: &str, extra: &str) -> JsonDocument {
    let raw = format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"tasks/cancel","params":{{"taskId":"{task}"{extra}}}}}"#
    );
    JsonDocument::new(raw.as_bytes(), &Limits::default()).unwrap()
}

impl Fixture {
    async fn lookup(
        &self,
        request: &JsonDocument,
        now: i64,
    ) -> Result<Option<McpReceivedTask>, StoreError> {
        let McpReceiverSession { session, server } = self.source;
        self.store
            .mcp_received_task_cancel_receipt(&self.owner, session, server, request, now)
            .await
    }
    async fn cancel(&self, request: &JsonDocument) -> Result<McpReceivedTask, StoreError> {
        let McpReceiverSession { session, server } = self.source;
        self.store
            .cancel_mcp_received_task_request(&self.owner, session, server, request, 20)
            .await
    }
}

#[actix::test]
async fn exact_cancellation_replays_after_expiry_without_reviving_or_retargeting_work() {
    let f = Fixture::new().await;
    let first = f.task(1).await;
    let second = f.task(2).await;
    let rpc = request("3", first.task_id(), "");
    assert!(f.lookup(&rpc, 19).await.unwrap().is_none());
    for _ in 0..2 {
        assert_eq!(
            f.cancel(&rpc).await.unwrap().status(),
            McpReceivedTaskStatus::Cancelled
        );
    }
    for changed in [
        request("3", second.task_id(), ""),
        request("3", first.task_id(), r#","_meta":{}"#),
    ] {
        assert!(matches!(
            f.cancel(&changed).await,
            Err(StoreError::IdempotencyConflict)
        ));
    }
    let distinct = request(r#""3""#, first.task_id(), "");
    assert!(f.lookup(&distinct, 20).await.unwrap().is_none());
    assert!(matches!(
        f.cancel(&distinct).await,
        Err(StoreError::Terminal)
    ));
    let saved = f.lookup(&rpc, 110).await.unwrap().unwrap();
    assert_eq!(saved.interaction_id(), first.interaction_id());
    assert_eq!(saved.status(), McpReceivedTaskStatus::Cancelled);
    let page = f
        .store
        .mcp_received_tasks(&f.owner, f.source, None, 2, 110)
        .await
        .unwrap();
    assert!(page.tasks.is_empty());
}

#[actix::test]
async fn a_receipt_pointing_to_live_work_cannot_establish_cancellation() {
    let f = Fixture::new().await;
    let first = f.task(1).await;
    let second = f.task(2).await;
    let rpc = request("3", first.task_id(), "");
    f.cancel(&rpc).await.unwrap();
    let swapped = request("3", second.task_id(), "");
    for (task, document) in [(&second, &swapped), (&first, &rpc)] {
        let id = task.task_id().to_owned();
        let digest = document.digest().to_string();
        f.store
            .connection
            .call(move |db| {
                db.execute(
                    "UPDATE mcp_received_task_cancel_receipts SET task_id=?1,request_digest=?2",
                    params![id, digest],
                )
            })
            .await
            .unwrap();
        let result = f.lookup(document, 20).await;
        if task.task_id() == second.task_id() {
            assert!(matches!(result, Err(StoreError::Corrupt)));
        } else {
            assert_eq!(
                result.unwrap().unwrap().status(),
                McpReceivedTaskStatus::Cancelled
            );
        }
    }
}
