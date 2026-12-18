use super::super::super::tests::{configured, pending};
use super::*;
use crate::{clock::SystemClock, store::SqliteStore};

#[actix::test]
async fn failed_creation_cannot_revoke_another_requests_progress_for_the_same_remote_id() {
    let db = SqliteStore::in_memory(Default::default()).await.unwrap();
    let config = McpClientConfig::new(Default::default(), BTreeMap::new(), None)
        .unwrap()
        .with_persistence(McpClientPersistence::new(db, Arc::new(SystemClock)));
    let fixture = configured(config).await;
    let wire = &fixture.wire;
    let raw = r#"{"task":{"taskId":"shared","status":"working","createdAt":"2026-01-01T00:00:00Z","lastUpdatedAt":"2026-01-01T00:00:00Z","ttl":null}}"#;
    for (number, payload) in [(11, raw), (12, raw), (13, "{}")] {
        let id = McpRequestId::Integer(number);
        let (mut request, mut receive) = pending(number);
        if number != 11 {
            // No durable intent exists for these two creation replies.
            request.task_key = Some(Digest::from_bytes([number as u8; 32]));
        }
        wire.pending.lock().unwrap().insert(id.clone(), request);
        let bytes = format!(r#"{{"jsonrpc":"2.0","id":{number},"result":{payload}}}"#);
        wire.route(bytes.as_bytes(), Some(&id), true).await.unwrap();
        let reply = receive.try_recv().unwrap();
        assert_eq!(reply.delivery, McpDelivery::ResponseReceived);
        assert_eq!(reply.raw_result.as_deref(), Some(payload.as_bytes()));
        if number != 11 {
            assert!(reply.task_registration.unwrap().is_err());
        }
    }
    let update = |number| {
        let raw = format!(
            r#"{{"jsonrpc":"2.0","method":"notifications/progress","params":{{"progressToken":{number},"progress":1}}}}"#
        );
        wire.progress(&document(&raw), None).unwrap()
    };
    for token in [12, 13] {
        assert!(matches!(
            update(token),
            McpNotification::Ignored(Ignored::UnknownProgressToken)
        ));
    }
    assert!(matches!(
        update(11),
        McpNotification::Progress {
            request_id: McpRequestId::Integer(11),
            ..
        }
    ));
    wire.close().await;
}
