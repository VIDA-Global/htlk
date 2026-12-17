use super::*;
use crate::{HostContext, mcp::client::McpTaskState};
use htlk_executable::{JsonDocument, digest::hash_bytes};

fn doc(raw: &str) -> JsonDocument {
    JsonDocument::new(raw.as_bytes(), &Limits::default()).unwrap()
}
fn intent() -> McpRemoteTaskIntent {
    McpRemoteTaskIntent {
        descriptor: doc(
            r#"{"name":"work","inputSchema":{"type":"object"},"execution":{"taskSupport":"required"}}"#,
        ),
        params: doc(r#"{"name":"work","arguments":{},"task":{"ttl":100}}"#),
        context: None,
        maximum: 1,
        deadline_ms: 900,
    }
}

async fn claimed() -> (
    SqliteStore,
    crate::mcp::client::McpOwner,
    McpRemoteTaskAddress,
) {
    let db = SqliteStore::in_memory(StoreConfig::default())
        .await
        .unwrap();
    let host = HostContext::new("alice".into(), &Limits::default()).unwrap();
    let owner = db
        .acquire_mcp_owner(&host, "worker", 1, 1000)
        .await
        .unwrap();
    let server = hash_bytes(b"one");
    let session = db.open_mcp_epoch(&owner, server, 10).await.unwrap().id;
    let address = McpRemoteTaskAddress {
        session,
        server,
        key: hash_bytes(b"call"),
    };
    let claim = |i| db.claim_mcp_remote_task(&owner, address, i, 20);
    for params in [
        r#"{"name":"other","task":{}}"#,
        r#"{"name":"work","arguments":[],"task":{}}"#,
        r#"{"name":"work"}"#,
    ] {
        assert_eq!(
            claim(McpRemoteTaskIntent {
                params: doc(params),
                ..intent()
            })
            .await,
            Err(StoreError::Invalid)
        );
    }
    assert!(claim(intent()).await.unwrap());
    assert!(!claim(intent()).await.unwrap());
    let changed = McpRemoteTaskIntent {
        params: doc(r#"{"name":"work","task":{"ttl":50}}"#),
        ..intent()
    };
    assert_eq!(claim(changed).await, Err(StoreError::IdempotencyConflict));
    let read = || db.inspect_mcp_remote_task_intent(&owner, server, address.key);
    assert!(read().await.unwrap().task.is_none());
    (db, owner, address)
}

#[actix::test]
async fn only_an_intact_acceptance_can_authorize_callbacks() {
    let (db, owner, address) = claimed().await;
    let McpRemoteTaskAddress {
        session,
        server,
        key,
    } = address;
    let read = || db.inspect_mcp_remote_task_intent(&owner, server, key);
    let raw = r#"{"taskId":"original","status":"working","createdAt":"1970-01-01T00:00:00.020Z","lastUpdatedAt":"1970-01-01T00:00:00.020Z","ttl":100}"#;
    let receipt = format!(r#"{{"task":{raw}}}"#);
    let accept = |bytes| {
        db.accept_mcp_remote_task(
            &owner,
            address,
            McpTaskState::from_document(doc(raw), &Limits::default()).unwrap(),
            bytes,
            20,
        )
    };
    assert_eq!(
        accept(receipt.replace("original", "wrong").into_bytes()).await,
        Err(StoreError::Invalid)
    );
    accept(receipt.as_bytes().to_vec()).await.unwrap();
    accept(receipt.as_bytes().to_vec()).await.unwrap();
    assert_eq!(
        accept(format!("{receipt} ").into_bytes()).await,
        Err(StoreError::IdempotencyConflict)
    );
    let resolve = |id, now| db.resolve_mcp_remote_task(&owner, session, server, id, now);
    let change = async |id: &str, bytes: String| {
        let id = id.to_owned();
        db.connection
            .call(move |tx| {
                tx.execute(
                    "UPDATE mcp_remote_tasks SET task_id=?1,acceptance=?2,acceptance_digest=?3",
                    params![
                        id,
                        bytes.as_bytes(),
                        hash_bytes(bytes.as_bytes()).to_string()
                    ],
                )
            })
            .await
            .unwrap();
    };
    change("borrowed", receipt.clone()).await;
    assert_eq!(
        resolve("borrowed", 21).await.unwrap_err(),
        StoreError::Corrupt
    );
    change("original", format!(r#"{{"task":{raw},"content":[]}}"#)).await;
    assert_eq!(read().await.unwrap_err(), StoreError::Corrupt);
    change("original", receipt.clone()).await;
    assert_eq!(
        resolve("original", 119).await.unwrap().acceptance.unwrap(),
        receipt.as_bytes()
    );
    assert_eq!(
        resolve("original", 120).await.unwrap_err(),
        StoreError::Expired
    );
}
