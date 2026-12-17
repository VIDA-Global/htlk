use super::super::super::tests::open;
use super::*;

fn document(raw: &str) -> JsonDocument {
    JsonDocument::new(raw.as_bytes(), &Limits::default()).unwrap()
}

fn padded(size: usize) -> JsonDocument {
    let raw = if size <= 4097 {
        r#"{"jsonrpc":"2.0","id":7,"method":"tasks/cancel","params":{"taskId":"@"}}"#
    } else {
        r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32602,"message":"@"}}"#
    };
    let bytes = raw.replace('@', &"x".repeat(size + 1 - raw.len()));
    let doc = document(&bytes);
    assert_eq!(doc.as_bytes().len(), size);
    doc
}

#[actix::test]
async fn saturation_cannot_borrow_reserved_cancellation_capacity_or_raise_wire_limits() {
    let f = open().await;
    let wire = &f.wire;
    let small =
        document(r#"{"jsonrpc":"2.0","id":1,"method":"tasks/result","params":{"taskId":"a"}}"#);
    let wait = || wire.control_capacity(&small, "tasks/result");
    let first = wait().unwrap();
    let second = wait().unwrap();
    assert_eq!(wait().err().unwrap().code(), FailureCode::Budget);
    let cancel = |len| wire.control_capacity(&padded(len), "tasks/cancel");
    assert_eq!(cancel(4097).err().unwrap().code(), FailureCode::Budget);
    let a = cancel(4096).unwrap();
    let b = cancel(4096).unwrap();
    assert_eq!(cancel(4096).err().unwrap().code(), FailureCode::Budget);
    drop((first, second));
    assert!(wait().is_ok());
    assert_eq!(cancel(4096).err().unwrap().code(), FailureCode::Budget);
    drop((a, b));
    assert!(cancel(4096).is_ok());
    assert_eq!(
        wire.send_control_reply(padded(8193), true)
            .await
            .unwrap_err()
            .code(),
        FailureCode::Budget
    );
    wire.send_control_reply(padded(8192), true).await.unwrap();
    wire.close().await;
}

#[actix::test]
async fn redelivery_preserves_the_original_result_wait_and_cancellation_target() {
    let f = open().await;
    let wire = &f.wire;
    let id = McpRequestId::Integer(7);
    let token = Arc::new(McpCancellation::new());
    let request = |task: &str| {
        document(&format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tasks/result","params":{{"taskId":"{task}"}}}}"#
        ))
    };
    assert!(wire.register_wait(&id, &request("a"), &token).unwrap());
    for _ in 0..4 {
        wire.start_task_control(request("a")).unwrap();
    }
    assert_eq!(
        wire.start_task_control(request("b")).unwrap_err().code(),
        FailureCode::McpProtocol
    );
    wire.route(
        br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}"#,
        None,
        false,
    )
    .await
    .unwrap();
    assert!(token.is_cancelled());
    wire.close().await;
}
