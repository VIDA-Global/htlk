use super::*;

fn resume(session: &McpClientSession, id: &str, status: &str) -> McpRemoteTask {
    let raw = format!(
        r#"{{"taskId":"{id}","createdAt":"2026-01-01T00:00:00Z","lastUpdatedAt":"2026-01-01T00:00:00Z","ttl":null,"status":"{status}"}}"#
    );
    let state = McpTaskState::from_document(doc(&raw), &Limits::default()).unwrap();
    session.resume_remote_task(state, None).unwrap()
}
fn token() -> Arc<McpCancellation> {
    Arc::new(McpCancellation::new())
}
fn limits() -> McpTaskLimits {
    McpTaskLimits::new(16384, 5000, 8, 8, 65536, 10).unwrap()
}

#[actix::test]
async fn only_related_rpc_errors_after_failed_or_cancelled_status_establish_a_result() {
    let config = McpClientConfig::new(Default::default(), Default::default(), None).unwrap();
    let client = NativeMcpClient::new(config).unwrap();
    let session = open(&client).await;
    for (id, status, correlated) in [
        ("rpc-live", "working", false),
        ("unrelated", "failed", false),
        ("rpc-failure", "failed", true),
        ("rpc-cancel", "cancelled", true),
    ] {
        let mut task = resume(&session, id, status);
        let first = task.result(limits(), token()).await.unwrap();
        assert!(matches!(first.reply.result, Ok(Err(_))));
        if correlated {
            assert_eq!(first.value, Ok(Some(())));
            let second = task.result(limits(), token()).await.unwrap();
            assert_eq!(second.value, Err(McpTaskError::InvalidTransition));
            assert_eq!(task.result_status, Some(task.state().status()));
        } else {
            assert_eq!(first.value, Err(McpTaskError::Retrieval));
            assert!(task.result_identity.is_none() && task.result_status.is_none());
        }
    }
    client.shutdown().await.unwrap();
}

#[actix::test]
async fn tool_results_cannot_contradict_terminal_status_or_reopen_completed_work() {
    let config = McpClientConfig::new(Default::default(), Default::default(), None).unwrap();
    let client = NativeMcpClient::new(config).unwrap();
    let session = open(&client).await;
    for (id, status) in [("failure", "completed"), ("success", "failed")] {
        let mut task = resume(&session, id, status);
        let received = task.result(limits(), token()).await.unwrap();
        assert_eq!(received.value, Err(McpTaskError::InvalidTransition));
        assert!(task.result_identity.is_none());
    }
    let mut cancelled = resume(&session, "late", "cancelled");
    assert_eq!(
        cancelled.result(limits(), token()).await.unwrap().value,
        Ok(Some(()))
    );
    assert_eq!(cancelled.result_status, Some(McpTaskStatus::Cancelled));
    let mut active = resume(&session, "ready", "working");
    assert_eq!(
        active.result(limits(), token()).await.unwrap().value,
        Ok(Some(()))
    );
    assert_eq!(
        active
            .get(limits(), token())
            .await
            .unwrap()
            .value
            .unwrap_err(),
        McpTaskError::InvalidTransition
    );
    assert_eq!(active.result_status, Some(McpTaskStatus::Completed));
    client.shutdown().await.unwrap();
}

#[actix::test]
async fn cancelled_wait_uses_a_fresh_control_and_failed_poll_preserves_its_reply() {
    let config = McpClientConfig::new(Default::default(), Default::default(), None).unwrap();
    let client = NativeMcpClient::new(config).unwrap();
    let session = open(&client).await;
    let mut active = resume(&session, "live", "working");
    let stop = token();
    stop.cancel();
    let McpTaskWait::Cancellation { reply, interrupted } =
        active.wait(limits(), stop).await.unwrap()
    else {
        panic!()
    };
    assert!(interrupted.is_none());
    assert_eq!(
        reply.unwrap().value.unwrap().unwrap().status(),
        McpTaskStatus::Cancelled
    );
    let mut missing = resume(&session, "missing", "working");
    let McpTaskWait::Observation(observed) = missing.wait(limits(), token()).await.unwrap() else {
        panic!()
    };
    assert!(observed.value.unwrap().is_none());
    assert!(matches!(observed.reply.result, Ok(Err(_))));
    assert_eq!(missing.state().status(), McpTaskStatus::Working);
    client.shutdown().await.unwrap();
}
