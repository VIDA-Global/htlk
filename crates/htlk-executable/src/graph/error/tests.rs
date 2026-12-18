use super::*;
use GraphRecordError as Error;
use std::error::Error as _;

#[test]
fn messages_identify_known_graph_sites_without_echoing_consumer_descriptions() {
    for (error, detail) in [
        (Error::InvalidShape("edge"), "edge record"),
        (Error::MissingField("destination"), "destination"),
        (Error::InvalidBound("timeout_ms"), "milliseconds"),
        (Error::InvalidBound("max_iterations"), "loop iteration"),
        (Error::AllocationFailed, "allocated"),
        (Error::DuplicateId("node"), "Node declarations"),
        (Error::DuplicateId("edge"), "Edge declarations"),
        (Error::NonCanonicalOrder("node"), "Node declarations"),
        (Error::NonCanonicalOrder("edge"), "Edge declarations"),
        (Error::UnknownEndpoint("source output"), "source node"),
        (Error::InvalidPorts("wait request input"), "required JSON"),
        (Error::InvalidPorts("primitive value output"), "named value"),
        (
            Error::InvalidPorts("MCP arguments input"),
            "named arguments",
        ),
    ] {
        assert!(error.to_string().contains(detail));
    }
    for site in ["edge", "node", "scope"] {
        assert!(Error::UnknownField(site).to_string().contains(site));
    }
    for error in [
        Error::MissingField("secret"),
        Error::InvalidBound("secret"),
        Error::UnknownField("secret"),
        Error::InvalidShape("secret"),
        Error::DuplicateId("secret"),
        Error::NonCanonicalOrder("secret"),
        Error::UnknownEndpoint("secret"),
        Error::InvalidPorts("secret"),
    ] {
        let message = error.to_string();
        assert!(!message.is_empty() && !message.contains("secret"));
    }
}

#[test]
fn graph_causes_keep_their_original_types_and_do_not_echo_rejected_text() {
    use crate::{Identifier, digest::Digest};
    let codec = htlk_cbor::decode(&[], &htlk_cbor::Limits::default()).unwrap_err();
    let id = "secret!".parse::<Identifier>().unwrap_err();
    let digest = "secret!".parse::<Digest>().unwrap_err();
    fn check<T: std::error::Error + PartialEq + 'static>(error: Error, cause: T) {
        assert_eq!(error.source().unwrap().downcast_ref::<T>(), Some(&cause));
        assert!(!error.to_string().contains("secret"));
    }
    check(Error::Codec(codec.clone()), codec.clone());
    check(Error::Identifier(id), id);
    check(Error::Digest(digest), digest);
    check(
        Error::Type(TypeError::UnknownBuiltin),
        TypeError::UnknownBuiltin,
    );
    check(
        Error::Expression(ExpressionError::UnknownFunction),
        ExpressionError::UnknownFunction,
    );
    for error in [
        ExpressionError::Codec(codec),
        ExpressionError::Identifier(id),
    ] {
        assert!(
            error
                .to_string()
                .contains(&error.source().unwrap().to_string())
        );
    }
}

#[test]
fn graph_and_execution_limits_identify_units_and_retain_the_codec_cause() {
    for (limit, unit) in [
        (LimitKind::Depth, "depth"),
        (LimitKind::DocumentBytes, "bytes"),
    ] {
        let graph = Error::LimitExceeded { limit, maximum: 47 };
        let options = Error::Options(ExecutionOptionsError::LimitExceeded { limit, maximum: 47 });
        for error in [&graph, &options] {
            let message = error.to_string();
            assert!(message.contains(unit) && message.contains("47"));
        }
        assert_ne!(graph.to_string(), options.to_string());
    }
    let cause = htlk_cbor::decode(&[], &htlk_cbor::Limits::default()).unwrap_err();
    let detail = cause.to_string();
    let error = Error::Options(ExecutionOptionsError::Codec(cause));
    assert!(error.to_string().contains(&detail));
    assert_eq!(
        error.source().unwrap().source().unwrap().to_string(),
        detail
    );
}
