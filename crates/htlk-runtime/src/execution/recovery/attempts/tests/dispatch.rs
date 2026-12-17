use super::*;
use htlk_executable::{McpBindingKind, McpTransport, ServerIdentity};

fn fixture() -> (McpBinding, StoredRecord, StoredRecord) {
    let limits = &Limits::default();
    let server = ServerIdentity::new(
        "docs".into(),
        McpTransport::Stdio,
        "peer".into(),
        "1".into(),
        limits,
    )
    .unwrap();
    let uri = "file:///doc";
    let binding = McpBinding::new(
        server,
        hash_bytes(b"descriptor"),
        McpBindingKind::Resource { uri: uri.into() },
        limits,
    )
    .unwrap();
    let effective = ExecutionLimits::new().with_attempt_timeout_ms(10).unwrap();
    let row = |family, payload| StoredRecord {
        key: key(family, hash_bytes(b"row")),
        revision: 1,
        final_record: false,
        payload,
    };
    let node = row(
        RecordFamily::Invocation,
        object([
            ("effective_limits", effective.to_value(limits).unwrap()),
            ("dispatch_protocol_key", Value::Text("key".into())),
            ("dispatch_deduplication", Value::Bool(true)),
        ])
        .unwrap(),
    );
    let attempt = row(
        RecordFamily::Attempt,
        object([
            ("owner_fence", Value::Integer(2)),
            ("timeout_ms", Value::Integer(10)),
            (
                "server_digest",
                Value::Text(binding.server().digest(limits).unwrap().to_string()),
            ),
            ("method", Value::Text("resources/read".into())),
            ("requested_uri", Value::Text(uri.into())),
            (
                "params",
                object([("uri", Value::Text(uri.into()))]).unwrap(),
            ),
            (
                "encoded_request",
                Value::Bytes(br#"{"uri":"file:///doc"}"#.to_vec()),
            ),
            ("protocol_key", Value::Text("key".into())),
            ("deduplication", Value::Bool(true)),
        ])
        .unwrap(),
    );
    (binding, node, attempt)
}

#[test]
fn reconstructed_request_must_match_exact_wire_bytes_uri_and_frozen_protocol() {
    let (binding, node, saved) = fixture();
    let limits = &Limits::default();
    let verify = |row: &StoredRecord| {
        request(row, &binding, object([])?, limits)?;
        protocol(row, &node, limits)
    };
    verify(&saved).unwrap();
    for change in [
        ("method", Value::Text("tools/call".into())),
        ("params", object([]).unwrap()),
        ("requested_uri", Value::Null),
        ("protocol_key", Value::Text("other".into())),
        ("deduplication", Value::Bool(false)),
        (
            "encoded_request",
            Value::Bytes(br#"{"uri": "file:///doc"}"#.to_vec()),
        ),
        (
            "encoded_request",
            Value::Text(r#"{"uri":"file:///doc"}"#.into()),
        ),
    ] {
        let mut changed = saved.clone();
        changed.payload = replace(&saved.payload, [change]).unwrap();
        assert_eq!(verify(&changed).unwrap_err().code(), FailureCode::Digest);
    }
}

#[test]
fn dispatch_fence_and_timeout_are_positive_and_inclusive_under_the_original_server() {
    let (binding, node, saved) = fixture();
    let verify =
        |row: &StoredRecord, fence| authority(row, &node, &binding, fence, &Limits::default());
    verify(&saved, 2).unwrap();
    verify(&saved, 3).unwrap();
    assert_eq!(verify(&saved, 1).unwrap_err().code(), FailureCode::Digest);
    for change in [
        ("timeout_ms", Value::Integer(0)),
        ("timeout_ms", Value::Integer(11)),
        ("owner_fence", Value::Integer(0)),
        (
            "server_digest",
            Value::Text(hash_bytes(b"other").to_string()),
        ),
    ] {
        let mut changed = saved.clone();
        changed.payload = replace(&saved.payload, [change]).unwrap();
        assert_eq!(verify(&changed, 2).unwrap_err().code(), FailureCode::Digest);
    }
}
