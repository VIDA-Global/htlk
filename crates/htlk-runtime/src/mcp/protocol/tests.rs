use super::*;
use base64::Engine;
use htlk_executable::{McpTransport, ServerIdentity};

#[test]
fn binary_content_limits_count_decoded_bytes_across_buffer_boundaries() {
    let limits = Limits {
        max_document_bytes: 2049,
        ..Default::default()
    };
    for n in [1023, 1024, 1025, 2049, 2050] {
        let encoded = base64::engine::general_purpose::STANDARD.encode(vec![0xff; n]);
        let expected = if n == 2050 {
            Err(McpValidationError::BinaryLimit)
        } else {
            Ok(())
        };
        assert_eq!(base64_data(&encoded, &limits), expected);
    }
    for invalid in ["TQ", "TQ=!", "TR==", "TQ==TQ=="] {
        assert_eq!(
            base64_data(invalid, &limits),
            Err(McpValidationError::BinaryEncoding)
        );
    }
}

#[test]
fn template_snapshots_bind_the_expanded_request_but_preserve_each_content_uri() {
    let limits = Limits::default();
    let server = ServerIdentity::new(
        "prod".into(),
        McpTransport::Stdio,
        "service".into(),
        "1".into(),
        &limits,
    )
    .unwrap();
    let descriptor = JsonDocument::new(
        br#"{"name":"page","uriTemplate":"file:///{page}"}"#,
        &limits,
    )
    .unwrap();
    let binding = McpBinding::new(
        server,
        descriptor.digest(),
        McpBindingKind::Template {
            uri_template: "file:///{page}".into(),
        },
        &limits,
    )
    .unwrap();
    let snapshot = format!(
        r#"{{"server_identity":"{}","descriptor_digest":"{}","requested_uri":"file:///one","contents":[{{"kind":"text","uri":"file:///part","text":"hello","mime_type":"text/plain"}}]}}"#,
        binding.server().digest(&limits).unwrap(),
        descriptor.digest()
    );
    let validate = |raw: &str, uri: &str| {
        let doc = JsonDocument::new(raw.as_bytes(), &limits).unwrap();
        validate_resource_snapshot(doc.value(), &binding, uri, &limits)
    };
    validate(&snapshot, "file:///one").unwrap();
    assert_eq!(
        validate(&snapshot, "file:///two"),
        Err(McpValidationError::SnapshotIdentity)
    );
    for bad in [
        snapshot.replace("\"contents\":", "\"extra\":true,\"contents\":"),
        snapshot.replace("\"kind\":", "\"data\":null,\"kind\":"),
        snapshot.replace("\"text/plain\"", "false"),
        snapshot.replace("\"hello\"", "null"),
    ] {
        assert_eq!(
            validate(&bad, "file:///one"),
            Err(McpValidationError::SnapshotShape)
        );
    }
}
