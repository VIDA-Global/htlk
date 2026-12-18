use super::*;
mod dispatch;
use htlk_executable::digest::hash_bytes;

fn response(delivery: McpDelivery) -> StoredRecord {
    StoredRecord {
        key: key(RecordFamily::Response, hash_bytes(b"attempt")),
        final_record: true,
        revision: 1,
        payload: object([
            ("influence_labels", Value::Array(vec![])),
            ("delivery", Value::Text(delivery.as_str().into())),
        ])
        .unwrap(),
    }
}

#[test]
fn failure_recovery_keeps_legacy_classifications_but_rejects_contradictory_evidence() {
    let limits = Limits::default();
    let mut saved = response(McpDelivery::PossiblySent);
    let code = |c: FailureCode| Value::Text(c.to_string());
    saved.payload = replace(
        &saved.payload,
        [("failure_code", code(FailureCode::EffectUncertain))],
    )
    .unwrap();
    check_response(&saved, &limits).unwrap();
    saved.payload = replace(
        &saved.payload,
        [("observed_failure_code", code(FailureCode::McpTimeout))],
    )
    .unwrap();
    check_response(&saved, &limits).unwrap();
    for (name, value) in [
        ("observed_failure_code", Value::Text("unknown".into())),
        ("observed_failure_code", Value::Null),
        ("raw", Value::Text("not bytes".into())),
        ("raw_digest", Value::Text(hash_bytes(b"lost").to_string())),
        ("failure_code", code(FailureCode::McpProtocol)),
    ] {
        let mut altered = saved.clone();
        altered.payload = replace(&saved.payload, [(name, value)]).unwrap();
        assert!(check_response(&altered, &limits).is_err(), "{name}");
    }
    saved.final_record = false;
    assert!(check_response(&saved, &limits).is_err());
}

#[test]
fn a_success_digest_cannot_authorize_an_observed_failure() {
    let limits = Limits::default();
    let mut saved = response(McpDelivery::ResponseReceived);
    let raw = br#"{"content":[]}"#;
    saved.payload = replace(
        &saved.payload,
        [
            ("raw", Value::Bytes(raw.to_vec())),
            ("raw_digest", Value::Text(hash_bytes(raw).to_string())),
        ],
    )
    .unwrap();
    check_response(&saved, &limits).unwrap();
    for change in [
        ("raw", Value::Bytes(b"{}".to_vec())),
        ("raw_digest", Value::Text(hash_bytes(b"other").to_string())),
        (
            "failure_code",
            Value::Text(FailureCode::McpTimeout.to_string()),
        ),
        (
            "delivery",
            Value::Text(McpDelivery::PossiblySent.as_str().into()),
        ),
    ] {
        let mut changed = saved.clone();
        changed.payload = replace(&saved.payload, [change]).unwrap();
        assert!(check_response(&changed, &limits).is_err());
    }
    saved.payload = replace(
        &saved.payload,
        [(
            "observed_failure_code",
            Value::Text(FailureCode::McpTimeout.to_string()),
        )],
    )
    .unwrap();
    assert!(check_response(&saved, &limits).is_err());
}
