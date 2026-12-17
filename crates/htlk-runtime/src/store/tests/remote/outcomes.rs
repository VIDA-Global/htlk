use super::*;
use crate::mcp::client::McpTaskStatus;
mod errors;

fn state(status: &str) -> McpTaskState {
    let raw = format!(
        r#"{{"taskId":"work","status":"{status}","createdAt":"1970-01-01T00:00:00.020Z","lastUpdatedAt":"1970-01-01T00:00:00.020Z","ttl":100}}"#
    );
    McpTaskState::from_document(doc(&raw), &Limits::default()).unwrap()
}

fn result(failed: bool) -> Vec<u8> {
    format!(r#"{{"content":[],"isError":{failed},"_meta":{{"io.modelcontextprotocol/related-task":{{"taskId":"work"}}}}}}"#).into_bytes()
}

async fn accepted() -> (
    SqliteStore,
    crate::mcp::client::McpOwner,
    McpRemoteTaskAddress,
) {
    let (mut db, owner, address) = claimed().await;
    db.config.limits.max_document_bytes = 4096;
    let task = state("working");
    let mut bytes = br#"{"task":"#.to_vec();
    bytes.extend(task.document().as_bytes());
    bytes.push(b'}');
    bytes.resize(513, b' ');
    let accept = |raw| db.accept_mcp_remote_task(&owner, address, task.clone(), raw, 20);
    assert_eq!(accept(bytes.clone()).await, Err(StoreError::Invalid));
    bytes.pop();
    accept(bytes).await.unwrap();
    (db, owner, address)
}

#[actix::test]
async fn joint_snapshot_and_result_cannot_commit_contradictory_terminal_evidence() {
    for (status, expected, failed) in [
        ("completed", McpTaskStatus::Completed, false),
        ("failed", McpTaskStatus::Failed, true),
        ("cancelled", McpTaskStatus::Cancelled, false),
    ] {
        let (db, owner, address) = accepted().await;
        let read = || db.inspect_mcp_remote_task_intent(&owner, address.server, address.key);
        let submit = |bytes| {
            db.update_mcp_remote_task(
                &owner,
                address,
                Some(state(status)),
                Some((false, bytes)),
                21,
            )
        };
        if status != "cancelled" {
            assert_eq!(submit(result(!failed)).await, Err(StoreError::Terminal));
            let unchanged = read().await.unwrap();
            assert_eq!(unchanged.task.unwrap().status(), McpTaskStatus::Working);
            assert!(unchanged.final_payload.is_none() && unchanged.result_status.is_none());
        }
        let mut bytes = result(failed);
        bytes.resize(513, b' ');
        assert_eq!(submit(bytes.clone()).await, Err(StoreError::Invalid));
        bytes.pop();
        submit(bytes.clone()).await.unwrap();
        let saved = read().await.unwrap();
        assert_eq!(saved.task.unwrap().status(), expected);
        assert_eq!(saved.result_status, Some(expected));
        assert_eq!(saved.final_payload, Some((false, bytes)));
        assert_eq!(saved.acceptance.unwrap().len(), 512);
        assert_eq!(
            submit(result(failed)).await,
            Err(StoreError::IdempotencyConflict)
        );
    }
}

#[actix::test]
async fn remote_error_requires_an_earlier_terminal_observation_and_exact_task_identity() {
    let (db, owner, address) = accepted().await;
    let error = r#"{"code":-32001,"message":"failed","_meta":{"io.modelcontextprotocol/related-task":{"taskId":"work"}}}"#;
    let save =
        |task, bytes| db.update_mcp_remote_task(&owner, address, task, Some((true, bytes)), 22);
    let bytes = error.as_bytes().to_vec();
    assert_eq!(
        save(Some(state("failed")), bytes.clone()).await,
        Err(StoreError::Invalid)
    );
    let read = || db.inspect_mcp_remote_task_intent(&owner, address.server, address.key);
    assert_eq!(
        read().await.unwrap().task.unwrap().status(),
        McpTaskStatus::Working
    );
    db.update_mcp_remote_task(&owner, address, Some(state("failed")), None, 23)
        .await
        .unwrap();
    assert_eq!(
        save(None, error.replace("work", "other").into_bytes()).await,
        Err(StoreError::Invalid)
    );
    save(None, bytes.clone()).await.unwrap();
    let saved = read().await.unwrap();
    assert_eq!(saved.final_payload, Some((true, bytes)));
    assert!(saved.result_status.is_none());
    assert_eq!(
        db.update_mcp_remote_task(&owner, address, Some(state("failed")), None, 120)
            .await,
        Err(StoreError::Expired)
    );
}
