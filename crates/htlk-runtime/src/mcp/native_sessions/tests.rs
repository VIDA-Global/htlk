use super::*;
use client::{McpGraphTaskPolicy as Policy, McpTaskError, McpToolTaskMode as Mode};

#[test]
fn exhausted_inventory_is_distinct_from_invalid_or_repeated_cursors() {
    let mut seen = Default::default();
    let mut next = |json: &str| {
        let document = JsonDocument::new(json.as_bytes(), &Limits::default()).unwrap();
        next_cursor(as_map(document.value()).unwrap(), &mut seen).map_err(|error| error.code())
    };
    assert_eq!(next("{}"), Err(FailureCode::McpDescriptor));
    assert_eq!(
        next(r#"{"nextCursor":null}"#),
        Err(FailureCode::McpProtocol)
    );
    assert_eq!(next(r#"{"nextCursor":""}"#).unwrap(), "");
    assert_eq!(next(r#"{"nextCursor":" "}"#).unwrap(), " ");
    assert_eq!(next(r#"{"nextCursor":""}"#), Err(FailureCode::McpProtocol));
}

#[actix::test]
async fn task_support_and_host_preference_jointly_select_the_requested_retention() {
    let mut sessions = NativeSessions::launch(BTreeMap::new(), 1000).unwrap();
    sessions.task_policy = Policy::Reject;
    assert_eq!(
        sessions.preferred_mode(true, false).unwrap_err().code(),
        FailureCode::McpDescriptor
    );
    assert_eq!(sessions.preferred_mode(false, true).unwrap(), Mode::Inline);
    for (policy, ttl, optional) in [
        (Policy::Required { ttl_ms: 47 }, 47, Mode::Inline),
        (
            Policy::Prefer { ttl_ms: 53 },
            53,
            Mode::Task { ttl_ms: Some(53) },
        ),
    ] {
        sessions.task_policy = policy;
        assert_eq!(sessions.preferred_mode(false, false).unwrap(), Mode::Inline);
        assert_eq!(sessions.preferred_mode(false, true).unwrap(), optional);
        assert_eq!(
            sessions.preferred_mode(true, false).unwrap(),
            Mode::Task { ttl_ms: Some(ttl) }
        );
    }
    sessions.shutdown().await.unwrap();
}

#[test]
fn uncertain_persistence_never_certifies_that_an_effect_was_not_sent() {
    let (delivery, error) = task_failure(McpTaskError::Persistence(FailureCode::EffectUncertain));
    assert_eq!(delivery, McpDelivery::PossiblySent);
    assert_eq!(error.code(), FailureCode::EffectUncertain);
    for (failure, code) in [
        (
            McpTaskError::Persistence(FailureCode::Fenced),
            FailureCode::Fenced,
        ),
        (McpTaskError::Expired, FailureCode::RetentionExpired),
        (McpTaskError::Limit, FailureCode::McpTimeout),
        (McpTaskError::Cancelled, FailureCode::Cancelled),
        (McpTaskError::InvalidTransition, FailureCode::McpProtocol),
    ] {
        let (delivery, error) = task_failure(failure);
        assert_eq!(delivery, McpDelivery::NotSent);
        assert_eq!(error.code(), code);
    }
}
