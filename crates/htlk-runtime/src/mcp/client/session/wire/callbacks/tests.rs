use super::super::tests::open;
use super::*;
#[cfg(feature = "sqlite")]
mod attribution;
#[cfg(feature = "sqlite")]
mod cancellation;

#[actix::test]
async fn redelivery_cannot_replace_an_active_token_or_exhaust_callback_capacity() {
    let f = open().await;
    let wire = &f.wire;
    let first = Arc::new(McpCancellation::new());
    let other = Arc::new(McpCancellation::new());
    let register = |id, token: &Arc<McpCancellation>, params: &str| {
        let raw =
            format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"roots/list","params":{params}}}"#);
        let doc = JsonDocument::new(raw.as_bytes(), &Limits::default()).unwrap();
        wire.register_callback(&McpRequestId::Integer(id), &doc, doc.digest(), token)
    };
    assert!(register(1, &first, "{}").unwrap());
    assert!(!register(1, &other, "{}").unwrap());
    assert_eq!(
        register(1, &other, r#"{"changed":true}"#)
            .unwrap_err()
            .code(),
        FailureCode::McpProtocol
    );
    assert!(register(2, &other, "{}").unwrap());
    for params in ["{}", r#"{"requestId":"1"}"#, r#"{"requestId":1}"#] {
        let raw =
            format!(r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{params}}}"#);
        wire.route(raw.as_bytes(), None, false).await.unwrap();
        assert_eq!(first.is_cancelled(), params == r#"{"requestId":1}"#);
        assert!(!other.is_cancelled());
    }
    assert_eq!(
        register(3, &other, "{}").unwrap_err().code(),
        FailureCode::Budget
    );
    assert_eq!(*wire.ended.borrow(), Some(McpSessionEnd::CallbackOverflow));
    wire.close().await;
}

#[actix::test]
async fn cancellation_of_a_result_wait_does_not_cancel_accepted_task_work() {
    let f = open().await;
    let wire = &f.wire;
    let id = McpRequestId::Integer(1);
    let task = Arc::new(McpCancellation::new());
    let wait = Arc::new(McpCancellation::new());
    let digest = Digest::from_bytes([1; 32]);
    wire.incoming
        .lock()
        .unwrap()
        .insert(id.clone(), (digest, task.clone()));
    wire.accepted_callbacks.lock().unwrap().insert(id);
    wire.task_waits
        .lock()
        .unwrap()
        .insert(McpRequestId::Integer(2), (digest, wait.clone()));
    for id in [1, 2] {
        let raw = format!(
            r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{id}}}}}"#
        );
        wire.route(raw.as_bytes(), None, false).await.unwrap();
        assert!(!task.is_cancelled());
        assert_eq!(wait.is_cancelled(), id == 2);
    }
    wire.close().await;
}
