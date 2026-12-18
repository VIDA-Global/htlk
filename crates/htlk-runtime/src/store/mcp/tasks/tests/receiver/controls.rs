use super::*;

#[actix::test]
async fn malformed_envelopes_and_invalid_task_parameters_have_distinct_failures() {
    let f = Fixture::new().await;
    let host = receiver(&f, McpClientService::ElicitationForm, 4, 2).unwrap();
    let call = async |raw: &str| {
        host.handle_request(
            &f.owner,
            f.source.server,
            f.source.session,
            &doc(raw),
            Arc::new(McpCancellation::new()),
        )
        .await
    };
    for raw in [
        r#"{"jsonrpc":"1.0","id":2,"method":"tasks/list"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tasks/list","result":null}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tasks/list","error":null}"#,
        r#"{"jsonrpc":"2.0","method":"tasks/list"}"#,
        r#"{"jsonrpc":"2.0","id":false,"method":"tasks/list"}"#,
    ] {
        assert_eq!(
            call(raw).await.unwrap_err().code(),
            FailureCode::McpProtocol
        );
    }
    for raw in [
        r#"{"jsonrpc":"2.0","id":2,"method":"tasks/get","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tasks/cancel","params":{"taskId":1}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tasks/list","params":false}"#,
    ] {
        let reply = call(raw).await.unwrap().unwrap();
        assert_eq!(member(reply.value(), "id"), &Value::Integer(2));
        assert_eq!(
            member(member(reply.value(), "error"), "code"),
            &Value::Integer(-32602)
        );
    }
}

#[actix::test]
async fn cancelling_a_result_wait_leaves_work_live_until_a_durable_cancel_request() {
    let f = Fixture::new().await;
    let host = receiver(&f, McpClientService::ElicitationForm, 4, 2).unwrap();
    let McpReceiverSession { session, server } = f.source;
    let id = f.receive(1, "elicitation/create").await;
    let original = f.store.mcp_interaction(&f.owner, id).await.unwrap();
    let request = JsonDocument::new(&original.request, &Limits::default()).unwrap();
    let task = host
        .accept(&f.owner, server, session, id, &request)
        .await
        .unwrap()
        .unwrap()
        .task;
    let call = async |method: &str, number: i64, cancelled: bool| {
        let raw = format!(
            r#"{{"jsonrpc":"2.0","id":{number},"method":"tasks/{method}","params":{{"taskId":"{}"}}}}"#,
            task.task_id()
        );
        let stop = Arc::new(McpCancellation::new());
        if cancelled {
            stop.cancel();
        }
        let reply = host
            .handle_request(&f.owner, server, session, &doc(&raw), stop)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(member(reply.value(), "id"), &Value::Integer(number));
        reply
    };
    let wait = call("result", 2, true).await;
    assert_eq!(
        member(member(wait.value(), "error"), "code"),
        &Value::Integer(-32800)
    );
    let get = call("get", 3, false).await;
    assert_eq!(
        member(get.value(), "result"),
        task.protocol_task(&Limits::default()).unwrap().value()
    );
    let cancel = call("cancel", 4, false).await;
    assert_eq!(
        member(member(cancel.value(), "result"), "status"),
        &Value::Text("cancelled".into())
    );
    assert_eq!(call("cancel", 4, false).await, cancel);
    let after = call("get", 5, false).await;
    assert_eq!(
        member(after.value(), "result"),
        member(cancel.value(), "result")
    );
}
