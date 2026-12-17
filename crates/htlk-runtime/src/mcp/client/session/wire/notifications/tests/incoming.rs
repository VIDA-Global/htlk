use super::super::super::tests::advertised;
use super::*;

fn event(
    wire: &Wire,
    method: &str,
    params: &str,
) -> Result<Option<McpNotification>, RuntimeFailure> {
    let method = format!("notifications/{method}");
    let frame = document(&format!(
        r#"{{"jsonrpc":"2.0","method":"{method}","params":{params}}}"#
    ));
    wire.notification(&method, &frame, None)
}

async fn server(capabilities: &str) -> Arc<Wire> {
    let config = McpClientConfig::new(Default::default(), Default::default(), None).unwrap();
    advertised(config, capabilities).await.wire
}

#[actix::test]
async fn task_progress_uses_the_earlier_of_remote_retention_and_original_request_deadline() {
    use tokio::time::Instant;
    let wire = server("{}").await;
    let state = |year| {
        let json = format!(
            r#"{{"taskId":"remote","status":"working","createdAt":"{year}-01-01T00:00:00Z","lastUpdatedAt":"{year}-01-01T00:00:00Z","ttl":5000}}"#
        );
        McpTaskState::from_document(document(&json), &wire.limits).unwrap()
    };
    let future = state(2099);
    let past = state(2000);
    let retained = |deadline, task: &McpTaskState| {
        let mut request = lease(1, Arc::new(McpCancellation::new()));
        request.deadline = deadline;
        let token = request.token.clone();
        wire.retain_task_progress(Some(request), task).unwrap();
        let deadline = wire.task_progress.lock().unwrap()[&token].lease.deadline;
        wire.finish_task_progress("remote");
        deadline
    };
    let start = Instant::now();
    let end = retained(start + Duration::from_secs(60), &future);
    let ttl = Duration::from_secs(5);
    assert!((start + ttl..=Instant::now() + ttl).contains(&end));
    for (deadline, task) in [
        (start + Duration::from_secs(1), &future),
        (start - Duration::from_secs(1), &past),
    ] {
        assert_eq!(retained(deadline, task), deadline);
    }
    let current = lease(2, Arc::new(McpCancellation::new()));
    wire.retain_task_progress(Some(current), &past).unwrap();
    let update = event(&wire, "progress", r#"{"progressToken":2,"progress":1}"#).unwrap();
    assert!(matches!(
        update,
        Some(McpNotification::Ignored(Ignored::ExpiredProgress))
    ));
    wire.close().await;
}

#[actix::test]
async fn catalog_change_and_subscription_are_independent_negotiated_signals() {
    let wire = server(r#"{"tools":{"listChanged":true},"prompts":{"listChanged":true},"resources":{"listChanged":true,"subscribe":false}}"#).await;
    for (name, kind) in [
        ("tools", McpCatalogChanged::Tools),
        ("prompts", McpCatalogChanged::Prompts),
        ("resources", McpCatalogChanged::ResourcesAndTemplates),
    ] {
        let method = format!("{name}/list_changed");
        assert!(matches!(event(&wire, &method, "{}").unwrap(),
            Some(McpNotification::CatalogChanged(actual)) if actual == kind));
    }
    for method in ["message", "resources/updated"] {
        assert!(matches!(
            event(&wire, method, "{}").unwrap(),
            Some(McpNotification::Ignored(Ignored::UnsupportedCapability))
        ));
    }
    assert!(event(&wire, "other", "{}").unwrap().is_none());
    wire.close().await;
}

#[actix::test]
async fn subscribed_updates_do_not_imply_a_local_subscription_and_logs_preserve_json() {
    let wire = server(r#"{"logging":{},"resources":{"subscribe":true}}"#).await;
    let updated = event(&wire, "resources/updated", r#"{"uri":"file:///a%20b"}"#).unwrap();
    assert!(matches!(updated, Some(McpNotification::ResourceUpdated {
        uri, subscription: McpResourceUpdateState::Unknown
    }) if uri == "file:///a%20b"));
    assert!(matches!(
        event(&wire, "resources/list_changed", "{}").unwrap(),
        Some(McpNotification::Ignored(Ignored::UnsupportedCapability))
    ));
    let params = r#"{"level":"notice","logger":"source","data":{"values":[null,false,1]}}"#;
    let Some(McpNotification::Logging {
        level,
        logger,
        data,
    }) = event(&wire, "message", params).unwrap()
    else {
        panic!("expected logging notification");
    };
    assert_eq!(level.as_str(), "notice");
    assert_eq!(logger.as_deref(), Some("source"));
    assert_eq!(data, document(r#"{"values":[null,false,1]}"#));
    let invalid = params.replace("notice", "verbose");
    assert!(
        matches!(event(&wire, "message", &invalid), Err(e) if e.code() == FailureCode::McpProtocol)
    );
    wire.close().await;
}
