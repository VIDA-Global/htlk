//! Receiver limits must cover a complete reply before any work is admitted.
use super::*;
mod services;

#[test]
fn polling_and_page_bounds_are_inclusive() {
    let wait = McpTaskReceiverWait::new;
    wait(1, 1, 1, 256).unwrap();
    wait(500, 500, 4096, isize::MAX as usize).unwrap();
    for result in [
        wait(0, 1, 1, 256),
        wait(i64::MAX as u64 + 1, 1, 1, 256),
        wait(1, 0, 1, 256),
        wait(1, 2, 1, 256),
        wait(1, 1, 0, 256),
        wait(1, 1, 4097, 256),
        wait(1, 1, 1, 255),
        wait(1, 1, 1, isize::MAX as usize + 1),
    ] {
        assert_eq!(result.unwrap_err().code(), FailureCode::Profile);
    }
}

fn timing(
    default_ttl_ms: u64,
    maximum_ttl_ms: u64,
    poll_interval_ms: u64,
) -> McpReceivedTaskTiming {
    McpReceivedTaskTiming {
        default_ttl_ms,
        maximum_ttl_ms,
        poll_interval_ms,
    }
}

#[test]
fn task_ledger_requires_one_complete_row_and_representable_expiration() {
    let limits = McpReceivedTaskLimits::new;
    let last = 253_402_300_799_999;
    let t = timing(1, last, 1);
    limits(1, 1, t, 256, 1280).unwrap();
    limits(65536, 65536, timing(last, last, i64::MAX as u64), 256, 1280).unwrap();
    for bad in [
        timing(0, 1, 1),
        timing(2, 1, 1),
        timing(1, last + 1, 1),
        timing(1, 1, 0),
        timing(1, 1, i64::MAX as u64 + 1),
    ] {
        assert_eq!(
            limits(1, 1, bad, 256, 1280).unwrap_err(),
            StoreError::Invalid
        );
    }
    for bad in [
        limits(0, 1, t, 256, 1280),
        limits(1, 0, t, 256, 1280),
        limits(65537, 1, t, 256, 1280),
        limits(1, 2, t, 256, 1280),
        limits(1, 1, t, 255, 1280),
        limits(1, 1, t, 256, 1279),
        limits(1, 1, t, 256, usize::MAX),
        limits(1, 1, t, usize::MAX, 1280),
    ] {
        assert_eq!(bad.unwrap_err(), StoreError::Invalid);
    }
}

#[actix::test]
async fn installation_reserves_envelope_space_within_transport_and_storage_bounds() {
    let f = Fixture::new(2, 1).await;
    let install = |result, response| {
        let quota = McpReceivedTaskLimits::new(2, 1, timing(1, 2, 1), result, 65536).unwrap();
        let wait = McpTaskReceiverWait::new(50, 1, 1, response).unwrap();
        let selected = McpTaskReceiverSettings::new(settings(2, 1).methods(), quota, wait).unwrap();
        McpTaskReceiver::new(config(f.first.clone(), f.clock.clone()), selected)
    };
    install(8448, 8704).unwrap();
    install(16384, 65536).unwrap();
    for bad in [
        install(8447, 8704),
        install(16385, 65536),
        install(8448, 8703),
        install(8448, 65537),
        McpTaskReceiver::new(config(f.first.clone(), f.clock.clone()), settings(33, 33)),
        McpTaskReceiver::new(config(f.first.clone(), f.clock.clone()), settings(4097, 1)),
    ] {
        assert_eq!(bad.err().unwrap().code(), FailureCode::Profile);
    }
}

async fn route(f: &Fixture, raw: &str) -> Result<Option<JsonDocument>, RuntimeFailure> {
    f.receiver
        .handle_request(
            &f.owner,
            f.session.server,
            f.session.id,
            &doc(raw),
            Arc::new(McpCancellation::new()),
        )
        .await
}

#[actix::test]
async fn malformed_envelopes_and_invalid_task_parameters_have_distinct_outcomes() {
    let f = Fixture::new(2, 1).await;
    assert!(route(&f, r#"{"method":"ping"}"#).await.unwrap().is_none());
    for raw in [
        r#"{"id":1}"#,
        r#"{"method":"tasks/list","id":1}"#,
        r#"{"jsonrpc":"2.0","method":"tasks/list","id":1,"result":null}"#,
        r#"{"jsonrpc":"2.0","method":"tasks/list","id":1,"error":null}"#,
    ] {
        assert_eq!(
            route(&f, raw).await.unwrap_err().code(),
            FailureCode::McpProtocol
        );
    }
    for raw in [
        r#"{"jsonrpc":"2.0","id":1,"method":"tasks/get"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tasks/result","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tasks/cancel","params":{"taskId":1}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tasks/list","params":{"cursor":1}}"#,
    ] {
        let reply = route(&f, raw).await.unwrap().unwrap();
        assert_eq!(error_code(&reply), -32602);
        assert_eq!(field(&reply, "id"), &Value::Integer(1));
    }
    assert_eq!(
        f.first.mcp_owner_usage(&f.owner).await.unwrap().calls_spent,
        0
    );
}

#[actix::test]
async fn list_cursor_resumes_after_the_last_returned_identity_without_dispatch() {
    let f = Fixture::new(4, 4).await;
    let mut expected = std::collections::BTreeSet::new();
    for id in ["1", "2", "3"] {
        let (_, task) = f
            .accept(&request(id, "sampling/createMessage", Some("{}")), 900)
            .await;
        assert!(expected.insert(task.task_id().to_owned()));
    }
    let mut query = doc(r#"{"jsonrpc":"2.0","id":4,"method":"tasks/list"}"#);
    for size in [2, 1] {
        let reply = f.handle(&query).await;
        let Value::Map(result) = field(&reply, "result") else {
            panic!()
        };
        let Some(Value::Array(tasks)) = result.get("tasks") else {
            panic!()
        };
        assert_eq!(tasks.len(), size);
        for task in tasks {
            let Value::Map(task) = task else {
                panic!()
            };
            let Some(Value::Text(id)) = task.get("taskId") else {
                panic!()
            };
            assert!(expected.remove(id));
        }
        if size == 1 {
            assert!(result.get("nextCursor").is_none());
        } else {
            let Some(Value::Text(cursor)) = result.get("nextCursor") else {
                panic!()
            };
            query = doc(&format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"tasks/list","params":{{"cursor":"{cursor}"}}}}"#
            ));
        }
    }
    assert!(expected.is_empty());
    assert_eq!(
        f.first.mcp_owner_usage(&f.owner).await.unwrap().calls_spent,
        0
    );
}
