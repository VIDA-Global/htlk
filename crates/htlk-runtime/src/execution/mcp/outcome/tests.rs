use super::*;
use crate::{failure::RuntimeFailure, mcp::client::McpRpcError};
use McpDelivery::{NotSent, PossiblySent, ResponseReceived};
use htlk_executable::{cbor::Limits, digest::hash_bytes};

const ERROR: &[u8] = br#"{"code":-32000,"message":"protected","data":[42]}"#;

#[cfg(feature = "sqlite")]
#[actix::test]
async fn renewal_during_discovery_preserves_the_original_unsent_protocol_failure() {
    use crate::execution::working::{WORKING, WorkingSet};
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let id = hash_bytes(b"catalog").to_string();
    let payload = object([("dispatch_state", Value::Text("prepared".into()))]).unwrap();
    let write = insert(RecordFamily::Attempt, &id, payload, false);
    step::commit(&runtime, &lease, format!("prepare:{id}"), vec![write], None)
        .await
        .unwrap();
    let read = async |family| {
        runtime
            .store
            .record(lease.run_id(), &key(family, &id))
            .await
            .unwrap()
    };
    let attempt = read(RecordFamily::Attempt).await;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let mut snapshot = WorkingSet::default();
    snapshot.reset(header.sequence);
    runtime.store.renew(&lease, 1001, 12000).await.unwrap();
    let writer = OutcomeWriter {
        runtime: &runtime,
        lease: &lease,
        attempt: &attempt,
    };
    let failure = || McpOutcome {
        delivery: NotSent,
        result: Err(RuntimeFailure::new(FailureCode::McpProtocol)),
    };
    let record = async |snapshot: WorkingSet| {
        WORKING
            .scope(Some(snapshot).into(), async {
                writer
                    .record(
                        failure(),
                        None,
                        &McpPolicy::default(),
                        Default::default(),
                        None,
                    )
                    .await
            })
            .await
    };
    let mut stale = WorkingSet::default();
    stale.reset(snapshot.sequence);
    record(snapshot).await.unwrap();
    let response = read(RecordFamily::Response).await;
    assert_eq!(
        string(&response.payload, "observed_failure_code").unwrap(),
        "MCP_PROTOCOL"
    );
    assert_eq!(string(&response.payload, "delivery").unwrap(), "not_sent");
    assert!(response.final_record && read(RecordFamily::Attempt).await.final_record);
    assert!(matches!(
        record(stale).await,
        Err(RuntimeError::Storage(crate::store::StoreError::Conflict))
    ));
    assert_eq!(read(RecordFamily::Response).await, response);
}

fn rpc() -> McpRpcError {
    McpRpcError::from_bytes(ERROR, &Limits::default()).unwrap()
}

#[cfg(feature = "sqlite")]
#[actix::test]
async fn only_a_reply_observed_strictly_before_the_attempt_deadline_can_publish_bytes() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let raw = br#"{"content":[]}"#;
    for (deadline, accepted) in [(1001_i64, true), (1000, false), (999, false)] {
        let id = hash_bytes(&deadline.to_be_bytes()).to_string();
        let payload = object([
            ("dispatch_state", Value::Text("possibly_sent".into())),
            ("dispatch_deadline_ms", Value::Integer(deadline)),
        ])
        .unwrap();
        let attempt = insert(RecordFamily::Attempt, &id, payload, false);
        step::commit(
            &runtime,
            &lease,
            format!("dispatch:{id}"),
            vec![attempt],
            None,
        )
        .await
        .unwrap();
        let read = async |family| {
            runtime
                .store
                .record(lease.run_id(), &key(family, &id))
                .await
                .unwrap()
        };
        let attempt = read(RecordFamily::Attempt).await;
        let writer = OutcomeWriter {
            runtime: &runtime,
            lease: &lease,
            attempt: &attempt,
        };
        let outcome = McpOutcome {
            delivery: ResponseReceived,
            result: Ok(raw.to_vec()),
        };
        let policy = McpPolicy::default();
        let record = writer.record(
            outcome,
            None,
            &policy,
            SecurityLabels::default(),
            Some(deadline),
        );
        assert!(
            crate::execution::processing::DEADLINE
                .scope(std::time::Instant::now(), record)
                .await
                .unwrap()
        );
        let response = read(RecordFamily::Response).await;
        assert!(response.final_record && read(RecordFamily::Attempt).await.final_record);
        let fields = map(&response.payload).unwrap();
        if accepted {
            assert_eq!(fields.get("raw"), Some(&Value::Bytes(raw.to_vec())));
        } else {
            assert!(fields.get("raw").is_none());
            assert_eq!(
                string(&response.payload, "observed_failure_code").unwrap(),
                FailureCode::McpTimeout.as_str()
            );
        }
    }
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
