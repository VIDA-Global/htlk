use super::*;
use crate::{failure::RuntimeFailure, mcp::client::McpRpcError};
use McpDelivery::{NotSent, PossiblySent, ResponseReceived};
use htlk_executable::{cbor::Limits, digest::hash_bytes};

const ERROR: &[u8] = br#"{"code":-32000,"message":"protected","data":[42]}"#;
fn rpc() -> McpRpcError {
    McpRpcError::from_bytes(ERROR, &Limits::default()).unwrap()
}

#[test]
fn raw_response_requires_received_delivery_and_inclusive_byte_budget() {
    let limits = Limits::default();
    for (delivery, maximum, safe, expected) in [
        (ResponseReceived, 2, false, None),
        (ResponseReceived, 1, false, Some(FailureCode::McpProtocol)),
        (NotSent, 2, false, Some(FailureCode::McpProtocol)),
        (PossiblySent, 2, false, Some(FailureCode::EffectUncertain)),
        (PossiblySent, 2, true, Some(FailureCode::McpProtocol)),
    ] {
        let outcome = McpOutcome {
            delivery,
            result: Ok(b"{}".to_vec()),
        };
        let saved = encode_response(&limits, maximum, outcome, None, safe).unwrap();
        let fields = map(&saved).unwrap();
        if let Some(code) = expected {
            assert_eq!(string(&saved, "failure_code").unwrap(), code.as_str());
            assert_eq!(
                string(&saved, "observed_failure_code").unwrap(),
                FailureCode::McpProtocol.as_str()
            );
            assert!(fields.get("raw").is_none() && fields.get("raw_digest").is_none());
        } else {
            assert_eq!(fields.get("raw"), Some(&Value::Bytes(b"{}".to_vec())));
            assert_eq!(digest(&saved, "raw_digest").unwrap(), hash_bytes(b"{}"));
            assert!(fields.get("failure_code").is_none());
        }
    }
}

#[test]
fn conflicting_delivery_or_success_never_retains_protocol_error_data() {
    let limits = Limits::default();
    for (delivery, success, maximum) in [
        (NotSent, false, ERROR.len()),
        (ResponseReceived, true, ERROR.len()),
        (ResponseReceived, false, ERROR.len() - 1),
    ] {
        let result = if success {
            Ok(b"{}".to_vec())
        } else {
            Err(RuntimeFailure::new(FailureCode::McpTransport))
        };
        let saved = encode_response(
            &limits,
            maximum,
            McpOutcome { delivery, result },
            Some(rpc()),
            false,
        )
        .unwrap();
        assert_eq!(
            string(&saved, "failure_code").unwrap(),
            FailureCode::McpProtocol.as_str()
        );
        assert_eq!(protocol_error(&saved, &limits).unwrap(), None);
        assert!(map(&saved).unwrap().get("raw").is_none());
    }
}

#[test]
fn replay_binds_protocol_error_bytes_shape_and_delivery_to_one_failure() {
    let mut limits = Limits {
        max_document_bytes: 8 * ERROR.len(),
        ..Default::default()
    };
    let outcome = McpOutcome {
        delivery: ResponseReceived,
        result: Err(RuntimeFailure::new(FailureCode::McpProtocol)),
    };
    let saved = encode_response(&limits, ERROR.len(), outcome, Some(rpc()), false).unwrap();
    assert!(protocol_error(&saved, &limits).unwrap() == Some(ERROR));
    let raw = Value::Bytes(ERROR.to_vec());
    let digest = Value::Text(hash_bytes(ERROR).to_string());
    let mut corrupt = vec![
        object([("protocol_error_digest", digest.clone())]).unwrap(),
        object([("protocol_error", raw), ("protocol_error_digest", digest)]).unwrap(),
        replace(&saved, [("raw", Value::Bytes(vec![]))]).unwrap(),
        replace(&saved, [("protocol_error", Value::Null)]).unwrap(),
        replace(&saved, [("delivery", Value::Text(NotSent.as_str().into()))]).unwrap(),
        replace(&saved, [("protocol_error", Value::Bytes(b"{}".to_vec()))]).unwrap(),
    ];
    for invalid in [b"{".as_slice(), b"{}", br#"{"code":1,"message":null}"#] {
        corrupt.push(
            replace(
                &saved,
                [
                    ("protocol_error", Value::Bytes(invalid.to_vec())),
                    (
                        "protocol_error_digest",
                        Value::Text(hash_bytes(invalid).to_string()),
                    ),
                ],
            )
            .unwrap(),
        );
    }
    for candidate in corrupt {
        assert_eq!(
            protocol_error(&candidate, &limits).unwrap_err().code(),
            FailureCode::Digest
        );
    }
    limits.max_document_bytes -= 1;
    assert_eq!(
        protocol_error(&saved, &limits).unwrap_err().code(),
        FailureCode::Digest
    );
}
