use super::super::tests::open;
#[cfg(feature = "sqlite")]
mod registration;
use super::*;
mod callbacks;
mod incoming;

#[actix::test]
async fn pending_progress_needs_dispatch_and_live_authority_before_advancing() {
    let fixture = open().await;
    let wire = &fixture.wire;
    let id = McpRequestId::Integer(7);
    let (pending, _receiver) = super::super::tests::pending(12);
    let sent = pending.sent.clone();
    let cancellation = pending.cancellation.clone();
    sent.store(false, Ordering::Release);
    wire.pending.lock().unwrap().insert(id.clone(), pending);
    let report = |n| {
        let json = format!(
            r#"{{"jsonrpc":"2.0","method":"notifications/progress","params":{{"progressToken":12,"progress":{n}}}}}"#
        );
        wire.progress(&document(&json), Some(&id)).unwrap()
    };
    assert!(matches!(
        report(5),
        McpNotification::Ignored(Ignored::UnknownProgressToken)
    ));
    sent.store(true, Ordering::Release);
    assert!(matches!(report(5),McpNotification::Progress{request_id,..} if request_id==id));
    assert!(matches!(
        report(5),
        McpNotification::Ignored(Ignored::NonMonotonicProgress)
    ));
    cancellation.cancel();
    assert!(matches!(
        report(6),
        McpNotification::Ignored(Ignored::ExpiredProgress)
    ));
    wire.close().await;
}

fn document(json: &str) -> JsonDocument {
    JsonDocument::new(json.as_bytes(), &Limits::default()).unwrap()
}

fn lease(token: i64, cancellation: Arc<McpCancellation>) -> ProgressLease {
    ProgressLease {
        request_id: McpRequestId::Integer(42),
        token: McpProgressToken::integer(token),
        cursor: ProgressCursor::default(),
        origin: None,
        deadline: tokio::time::Instant::now() + Duration::from_secs(60),
        cancellation,
    }
}

#[actix::test]
async fn task_progress_cannot_cross_streams_or_outlive_the_request() {
    let fixture = open().await;
    let wire = &fixture.wire;
    let task=McpTaskState::from_document(document(r#"{"taskId":"remote","status":"working","createdAt":"2025-01-01T00:00:00Z","lastUpdatedAt":"2025-01-01T00:00:00Z","ttl":null}"#),&wire.limits).unwrap();
    let stop = Arc::new(McpCancellation::new());
    let keep = Arc::new(McpCancellation::new());
    let report = |token, id| {
        let json = format!(
            r#"{{"jsonrpc":"2.0","method":"notifications/progress","params":{{"progressToken":{token},"progress":1}}}}"#
        );
        wire.progress(&document(&json), Some(&McpRequestId::Integer(id)))
            .unwrap()
    };
    wire.retain_task_progress(Some(lease(1, stop.clone())), &task)
        .unwrap();
    assert!(matches!(
        report(1, 41),
        McpNotification::Ignored(Ignored::WrongProgressRequest)
    ));
    assert!(matches!(
        report(1, 42),
        McpNotification::Progress {
            request_id: McpRequestId::Integer(42),
            ..
        }
    ));
    assert!(matches!(
        report(1, 42),
        McpNotification::Ignored(Ignored::NonMonotonicProgress)
    ));
    wire.retain_task_progress(Some(lease(2, keep.clone())), &task)
        .unwrap();
    assert_eq!(
        wire.retain_task_progress(Some(lease(3, keep.clone())), &task)
            .unwrap_err()
            .code(),
        FailureCode::Budget
    );
    stop.cancel();
    assert!(matches!(
        report(1, 42),
        McpNotification::Ignored(Ignored::ExpiredProgress)
    ));
    let mut expired = lease(3, keep.clone());
    expired.deadline = tokio::time::Instant::now();
    wire.retain_task_progress(Some(expired), &task).unwrap();
    assert!(matches!(
        report(3, 42),
        McpNotification::Ignored(Ignored::ExpiredProgress)
    ));
    wire.retain_task_progress(Some(lease(4, keep)), &task)
        .unwrap();
    assert!(matches!(report(2, 42), McpNotification::Progress { .. }));
    wire.finish_task_progress("remote");
    assert!(matches!(
        report(4, 42),
        McpNotification::Ignored(Ignored::UnknownProgressToken)
    ));
    wire.close().await;
}

#[actix::test]
async fn overlapping_subscription_acks_need_a_fresh_uncontested_confirmation() {
    use McpResourceUpdateState::*;
    let fixture = open().await;
    let wire = &fixture.wire;
    let params = obj([("uri", Value::Text("file:///a".into()))]).unwrap();
    let observe = || {
        let McpNotification::ResourceUpdated { subscription, .. } = wire
            .resource_update(Some(as_map(&params).unwrap()))
            .unwrap()
        else {
            unreachable!()
        };
        subscription
    };
    let subscribe = || {
        wire.begin_subscription("resources/subscribe", &params)
            .unwrap()
    };
    let unsubscribe = || {
        wire.begin_subscription("resources/unsubscribe", &params)
            .unwrap()
    };
    let ack = Ok(document("{}"));
    assert_eq!(observe(), Unknown);
    let first = subscribe();
    assert_eq!(observe(), Subscribing);
    let second = unsubscribe();
    assert_eq!(observe(), Uncertain);
    wire.finish_subscription(second, Some(&ack), true);
    wire.finish_subscription(first, Some(&ack), true);
    assert_eq!(observe(), Uncertain);
    wire.finish_subscription(subscribe(), Some(&ack), true);
    assert_eq!(observe(), Subscribed);
    wire.finish_subscription(unsubscribe(), None, false);
    assert_eq!(observe(), Subscribed);
    wire.finish_subscription(unsubscribe(), None, true);
    assert_eq!(observe(), Uncertain);
    wire.finish_subscription(unsubscribe(), Some(&ack), true);
    assert_eq!(observe(), Unsubscribed);
    for uri in ["file:///b", "file:///c"] {
        let fields = obj([("uri", Value::Text(uri.into()))]).unwrap();
        let result = wire.begin_subscription("resources/subscribe", &fields);
        if uri == "file:///b" {
            assert!(result.unwrap().is_some())
        } else {
            assert_eq!(result.err().unwrap().code(), FailureCode::Budget)
        }
    }
    assert_eq!(observe(), Unsubscribed);
    wire.close().await;
}
