use super::*;
use crate::{ValueType, ValueTypeKind};

#[test]
fn trailing_separator_reports_its_byte_without_echoing_the_identifier() {
    let error = "private_".parse::<Identifier>().unwrap_err();
    assert_eq!(error, ParseIdentifierError::InvalidSeparator { offset: 7 });
    let message = error.to_string();
    assert!(message.contains("byte 7"));
    assert!(!message.contains("private"));
}

#[test]
fn policy_default_errors_distinguish_type_and_range_without_echoing_values() {
    use crate::{ExecutionLimits, ExecutionOptionsError, PolicyError};
    use std::error::Error;

    let map =
        Map::try_from_entries([("max_tokens".into(), Value::Text("private".into()))]).unwrap();
    let wrong_type = ExecutionLimits::from_value(&Value::Map(map), &Limits::default()).unwrap_err();
    let overflow = ExecutionLimits::new()
        .with_max_tokens(u64::MAX)
        .unwrap_err();
    assert_eq!(
        wrong_type,
        ExecutionOptionsError::InvalidFieldType("max_tokens")
    );
    assert_eq!(overflow, ExecutionOptionsError::OutOfRange("max_tokens"));
    for (cause, detail) in [(wrong_type, "type"), (overflow, "i64::MAX")] {
        let error = PolicyError::from(cause);
        let message = error.to_string();
        assert!(message.contains("policy defaults"));
        assert!(message.contains("max_tokens"));
        assert!(message.contains(detail));
        assert!(!message.contains("private"));
        assert!(error.source().unwrap().to_string().contains(detail));
    }
}

#[test]
fn envelope_preserves_noncanonical_cbor_errors_before_record_validation() {
    use crate::{EnvelopeError, ExecutableEnvelope, cbor::ErrorKind};

    let limits = Limits::default();
    for simple in [20, 21, 22] {
        let error = ExecutableEnvelope::decode(&[0xf8, simple], &limits).unwrap_err();
        let EnvelopeError::Codec(ref cause) = error else {
            panic!("expected a CBOR error");
        };
        assert_eq!(cause.kind(), &ErrorKind::NonCanonicalEncoding);
        assert!(error.to_string().contains(&cause.to_string()));
        assert_eq!(
            ExecutableEnvelope::decode(&[0xe0 | simple], &limits).unwrap_err(),
            EnvelopeError::ExpectedRecord
        );
    }
}

#[test]
fn a_library_preserves_declared_variables_and_rejects_duplicate_parameters() {
    let l = &Limits::default();
    let name: Identifier = "element".parse().unwrap();
    let ty = ValueType::new(ValueTypeKind::Var(name.clone()), TypeContext::Signature, l).unwrap();
    let port = Port::new(ty, true);
    let make = |names| FunctionSignature::new(names, vec![port.clone()], port.clone(), l);
    let error = make(vec![name.clone(), name.clone()]).unwrap_err();
    assert_eq!(error, MetadataError::DuplicateTypeParameter);
    assert!(error.to_string().contains("duplicate"));
    let unresolved = MetadataError::UndeclaredTypeVariable.to_string();
    assert!(unresolved.contains("undeclared") && unresolved.contains("signature"));
    let signature = make(vec![name.clone()]).unwrap();
    let library = Library::new(
        "example".into(),
        "1".into(),
        Digest::from_bytes([5; 32]),
        vec![("echo".parse().unwrap(), signature.clone())],
        l,
    )
    .unwrap();
    let decoded = Library::decode(&library.encode(l).unwrap(), l).unwrap();
    let function = decoded.function("echo").unwrap();
    assert_eq!(function.type_parameters(), &[name]);
    assert_eq!(function, &signature);
}

#[test]
fn binding_kinds_preserve_exact_resource_uris_and_independent_schema_identities() {
    let l = &Limits::default();
    let server = ServerIdentity::new(
        "site".into(),
        McpTransport::Stdio,
        "server".into(),
        "1".into(),
        l,
    )
    .unwrap();
    let descriptor = Digest::from_bytes([3; 32]);
    for kind in [
        McpBindingKind::Template {
            uri_template: "test://site/{name}".into(),
        },
        McpBindingKind::Prompt { name: "ask".into() },
        McpBindingKind::Tool {
            name: "write".into(),
            input_schema: Digest::from_bytes([1; 32]),
            output_schema: None,
            result_policy: Box::default(),
        },
        McpBindingKind::Resource {
            uri: "test://a%2Fb".into(),
        },
        McpBindingKind::Tool {
            name: "read".into(),
            input_schema: Digest::from_bytes([1; 32]),
            output_schema: Some(Digest::from_bytes([2; 32])),
            result_policy: Box::default(),
        },
    ] {
        let binding = McpBinding::new(server.clone(), descriptor, kind.clone(), l).unwrap();
        let recovered = McpBinding::decode(&binding.encode(l).unwrap(), l).unwrap();
        assert_eq!(recovered.kind(), &kind);
        assert_eq!(recovered, binding);
    }
    let error = McpBindingKind::fields("secret").unwrap_err();
    assert_eq!(error, MetadataError::UnknownBindingKind);
    assert!(error.to_string().contains("binding kind"));
    assert!(!error.to_string().contains("secret"));
}

#[test]
fn profile_admission_checks_core_and_protocol_versions_independently() {
    let limits = &Limits::default();
    let id = Digest::from_bytes([4; 32]);
    let engine = EngineIdentity::new("test".into(), "1".into(), "data".into(), id, limits).unwrap();
    let profile =
        ExecutionProfile::new(id, engine.clone(), engine.clone(), engine, id, limits).unwrap();
    let Value::Map(original) = profile.to_value(limits).unwrap() else {
        panic!()
    };
    for (field, expected, detail) in [
        (
            "core_version",
            MetadataError::UnsupportedCoreVersion,
            "core",
        ),
        (
            "mcp_protocol_version",
            MetadataError::UnsupportedMcpVersion,
            "MCP",
        ),
    ] {
        let changed = Map::try_from_entries(original.iter().map(|(key, value)| {
            let changed = if key == field {
                Value::Text("private".into())
            } else {
                value.clone()
            };
            (key.to_owned(), changed)
        }))
        .unwrap();
        let error = ExecutionProfile::from_value(&Value::Map(changed), limits).unwrap_err();
        assert_eq!(error, expected);
        assert!(error.to_string().contains(detail) && !error.to_string().contains("private"));
    }
    let error = McpTransport::parse("private").unwrap_err();
    assert_eq!(error, MetadataError::UnsupportedTransport);
    assert!(error.to_string().contains("transport") && !error.to_string().contains("private"));
}
