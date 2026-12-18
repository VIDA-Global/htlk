use super::*;
use crate::store::{McpReceivedTaskLimits, McpReceivedTaskTiming};

#[test]
fn only_receivers_hold_a_full_cancellation_reserve_until_shutdown() {
    let mut config = McpClientConfig::new(Default::default(), BTreeMap::new(), None).unwrap();
    let memory = Arc::new(tokio::sync::Semaphore::new(65537));
    assert!(reserve(&memory, &config).unwrap().is_none());
    let timing = McpReceivedTaskTiming {
        default_ttl_ms: 100,
        maximum_ttl_ms: 500,
        poll_interval_ms: 5,
    };
    config.task_receiver = Some(
        McpTaskReceiverSettings::new(
            McpTaskReceiverMethods {
                sampling: true,
                elicitation: false,
            },
            McpReceivedTaskLimits::new(4, 2, timing, 16384, 69632).unwrap(),
            McpTaskReceiverWait::new(200, 5, 2, 16640).unwrap(),
        )
        .unwrap(),
    );
    let held = reserve(&memory, &config).unwrap().unwrap();
    assert_eq!(memory.available_permits(), 1);
    assert_eq!(
        reserve(&memory, &config).unwrap_err().code(),
        FailureCode::Budget
    );
    drop(held);
    assert_eq!(memory.available_permits(), 65537);
    config.options.cancel_reserve_bytes = 32768;
    config.limits.validate_with(&config.options).unwrap();
    let _held = reserve(&memory, &config).unwrap().unwrap();
    assert_eq!(memory.available_permits(), 32769);
    config.options.cancel_slots = 3;
    assert!(config.limits.validate_with(&config.options).is_err());
    config.options.cancel_slots = 2;
    config.options.timing.owner_poll = Duration::ZERO;
    assert!(config.limits.validate_with(&config.options).is_err());
}

#[actix::test]
async fn transport_mismatch_is_rejected_before_opening_the_endpoint() {
    let fixture = super::super::tests::open().await;
    let wire = &fixture.wire;
    let http = McpEndpoint::Http {
        url: "http://127.0.0.1/".into(),
        headers: BTreeMap::new(),
    };
    let stdio = McpEndpoint::Stdio {
        program: "missing-fixture-program".into(),
        arguments: vec![],
        environment: BTreeMap::new(),
    };
    for (kind, endpoint) in [
        (McpTransport::Stdio, http),
        (McpTransport::StreamableHttp, stdio),
    ] {
        let server = ServerIdentity::new(
            "test".into(),
            kind,
            "fixture".into(),
            "1".into(),
            &wire.limits,
        )
        .unwrap();
        let error = transport(endpoint, &server, &wire.owner, &wire.limits, &wire.config)
            .err()
            .unwrap();
        assert_eq!(error.code(), FailureCode::McpIdentity);
    }
    wire.close().await;
}
