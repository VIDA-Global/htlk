use super::*;

#[actix::test]
async fn a_cancelled_reply_remains_bound_to_its_work_generation_after_synchronization() {
    let f = Fixture::new().await;
    let task = f.task(1).await;
    let id = task.interaction_id();
    f.store.cancel_mcp_work(&f.owner, id, 20).await.unwrap();
    let reply = br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32800,"message":"cancelled"}}"#;
    let work = f
        .store
        .record_mcp_cancelled_reply(&f.owner, id, reply.to_vec(), 21)
        .await
        .unwrap();
    let read = async || {
        f.store
            .mcp_received_task(
                &f.owner,
                f.source.session,
                f.source.server,
                task.task_id(),
                22,
            )
            .await
    };
    let change = async |generation: i64| {
        f.store
            .connection
            .call(move |db| {
                db.execute(
                    "UPDATE mcp_interactions SET generation=?1 WHERE interaction_id=?2",
                    params![generation, id.to_string()],
                )
            })
            .await
            .unwrap();
    };
    for stage in ["before synchronization", "after synchronization"] {
        change(work.generation + 1).await;
        assert!(matches!(read().await, Err(StoreError::Corrupt)), "{stage}");
        change(work.generation).await;
        let restored = read().await.unwrap();
        assert_eq!(restored.status(), McpReceivedTaskStatus::Cancelled);
        let result = restored.result().unwrap();
        assert!(result.is_error());
        assert_eq!(result.source_reply_digest(), work.reply_digest);
        assert_eq!(restored.revision, task.revision + 1);
    }
}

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
    let work = || f.store.mcp_interaction(&f.owner, first.interaction_id());
    let initial = work().await.unwrap();
    assert_eq!(initial.state, McpWorkState::Pending);
    for _ in 0..2 {
        assert_eq!(
            f.cancel(&rpc).await.unwrap().status(),
            McpReceivedTaskStatus::Cancelled
        );
        let cancelled = work().await.unwrap();
        assert_eq!(cancelled.state, McpWorkState::Cancelled);
        assert_eq!(cancelled.revision, initial.revision + 1);
        assert_eq!(
            f.store
                .mcp_interaction(&f.owner, second.interaction_id())
                .await
                .unwrap()
                .state,
            McpWorkState::Pending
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
