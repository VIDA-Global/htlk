use super::*;
mod services;
mod tasks;
mod url;

#[test]
fn subscription_keys_are_independently_bounded_in_utf8_bytes_and_preserved_exactly() {
    let limits = Limits {
        max_document_bytes: 128,
        ..Default::default()
    };
    let uri = "file:///a%2Fb#01";
    let subscriber = "é".repeat(8);
    let consumer = McpSubscriptionConsumer::new(uri.into(), subscriber.clone(), &limits).unwrap();
    assert_eq!(consumer.uri(), uri);
    assert_eq!(consumer.subscriber(), subscriber);
    for (resource, key) in [
        ("", "user"),
        (uri, ""),
        ("file:///a%2Fb#012", "user"),
        (uri, "ééééééééx"),
    ] {
        let invalid = McpSubscriptionConsumer::new(resource.into(), key.into(), &limits);
        assert_eq!(invalid.err().unwrap().code(), FailureCode::Input);
    }
}

#[test]
fn task_wait_pages_and_reply_capacity_are_admitted_before_dispatch() {
    let wait = |timeout, poll, page, bytes| {
        McpTaskReceiverWait::with_page_ceiling(timeout, poll, page, bytes, 5)
    };
    wait(10, 10, 5, 256).unwrap();
    for (timeout, poll, page, bytes) in [
        (0, 1, 1, 256),
        (10, 0, 1, 256),
        (10, 11, 1, 256),
        (10, 1, 0, 256),
        (10, 1, 6, 256),
        (10, 1, 5, 255),
        (10, 1, 5, usize::MAX),
    ] {
        assert!(wait(timeout, poll, page, bytes).is_err());
    }
}

#[test]
fn transport_reserves_cover_every_cancel_slot_and_deadlines_fit_their_parent() {
    let options = McpClientOptions {
        cancel_slots: 3,
        cancel_request_bytes: 100,
        cancel_reply_bytes: 200,
        cancel_reserve_bytes: 900,
        timing: McpTiming {
            shutdown: Duration::from_secs(1),
            drain: Duration::from_secs(1),
            stdin_close: Duration::from_millis(100),
            transport_close: Duration::from_millis(100),
            ..Default::default()
        },
        ..Default::default()
    };
    let create =
        |options| McpClientConfig::with_options(Default::default(), BTreeMap::new(), None, options);
    assert_eq!(create(options.clone()).unwrap().options().cancel_slots, 3);
    for change in [
        |o: &mut McpClientOptions| o.cancel_reserve_bytes -= 1,
        |o: &mut McpClientOptions| o.cancel_slots = usize::MAX,
        |o: &mut McpClientOptions| o.cancel_request_bytes = isize::MAX as usize,
        |o: &mut McpClientOptions| o.timing.stdin_close += Duration::from_millis(1),
        |o: &mut McpClientOptions| o.timing.drain += Duration::from_millis(1),
        |o: &mut McpClientOptions| o.timing.task_poll = Duration::MAX,
        |o: &mut McpClientOptions| o.graph_task_poll_ms = 0,
        |o: &mut McpClientOptions| o.host_threads = 0,
        |o: &mut McpClientOptions| o.oauth.bytes = 0,
    ] {
        let mut invalid = options.clone();
        change(&mut invalid);
        assert!(create(invalid).is_err());
    }
}

#[test]
fn client_capacity_is_admitted_before_channel_or_transport_allocation() {
    let exact = McpClientLimits {
        owner_identities: 65536,
        pending_requests: 65536,
        callbacks: 65536,
        events: 65536,
        requests_per_session: 65536,
        frame_bytes: 1024,
        retained_bytes: 3072,
        timeout_ms: 10,
        cancellation_grace_ms: 10,
        ..Default::default()
    };
    exact.validate().unwrap();
    let invalid = |limits| {
        assert!(
            matches!(McpClientConfig::new(limits,BTreeMap::new(),None),Err(e) if e.code()==FailureCode::Profile)
        )
    };
    for edit in [
        |l: &mut McpClientLimits| l.owner_identities += 1,
        |l: &mut McpClientLimits| l.events += 1,
        |l: &mut McpClientLimits| l.pending_requests += 1,
        |l: &mut McpClientLimits| l.callbacks += 1,
        |l: &mut McpClientLimits| l.retained_bytes -= 1,
        |l: &mut McpClientLimits| l.cancellation_grace_ms += 1,
        |l: &mut McpClientLimits| l.cancellation_grace_ms = 0,
        |l: &mut McpClientLimits| l.timeout_ms = u64::MAX,
        |l: &mut McpClientLimits| l.catalog_items = 0,
        |l: &mut McpClientLimits| l.messages_per_session = usize::MAX,
    ] {
        let mut limits = exact.clone();
        edit(&mut limits);
        invalid(limits);
    }
    #[cfg(target_pointer_width = "64")]
    {
        let mut limits = exact;
        limits.retained_bytes = u32::MAX as usize;
        limits.validate().unwrap();
        limits.retained_bytes += 1;
        invalid(limits);
    }
}

#[cfg(feature = "sqlite")]
#[actix::test]
async fn graph_task_selection_requires_durable_ownership_and_a_positive_signed_ttl() {
    use McpGraphTaskPolicy::{Prefer, Reject, Required};
    let config = McpClientConfig::new(Default::default(), BTreeMap::new(), None).unwrap();
    let db = crate::store::SqliteStore::in_memory(Default::default())
        .await
        .unwrap();
    let persistence = McpClientPersistence::new(db, Arc::new(crate::clock::SystemClock));
    let durable = config.clone().with_persistence(persistence);
    assert_eq!(
        config
            .clone()
            .with_graph_tasks(Reject)
            .unwrap()
            .graph_task_policy(),
        Reject
    );
    for (ttl_ms, accepted) in [
        (0, false),
        (1, true),
        (i64::MAX as u64, true),
        (i64::MAX as u64 + 1, false),
    ] {
        for policy in [Required { ttl_ms }, Prefer { ttl_ms }] {
            assert!(
                matches!(config.clone().with_graph_tasks(policy),Err(e) if e.code()==FailureCode::Profile)
            );
            let selected = durable.clone().with_graph_tasks(policy);
            if !accepted {
                assert!(matches!(selected,Err(e) if e.code()==FailureCode::Profile));
            } else {
                assert_eq!(selected.unwrap().graph_task_policy(), policy);
            }
        }
    }
    assert_eq!(durable.graph_task_policy(), Reject);
}
