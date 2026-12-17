use super::*;
use GraphRecordError as Error;
use std::error::Error as _;

#[test]
fn messages_identify_known_graph_sites_without_echoing_consumer_descriptions() {
    for (error, detail) in [
        (Error::InvalidShape("edge"), "edge record"),
        (Error::DuplicateId("edge"), "Edge declarations"),
        (Error::NonCanonicalOrder("node"), "sorted"),
        (Error::UnknownEndpoint("source output"), "source node"),
        (Error::InvalidPorts("wait request input"), "required JSON"),
    ] {
        assert!(error.to_string().contains(detail));
    }
    for error in [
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
