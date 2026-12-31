use super::*;
mod negotiation;
mod replay;
mod reservations;
use crate::store::StoreError;
use htlk_executable::{McpTransport, ServerIdentity, cbor::Limits, digest::hash_bytes};

fn resource() -> McpBinding {
    let limits = Limits::default();
    let server = ServerIdentity::new(
        "source".into(),
        McpTransport::Stdio,
        "peer".into(),
        "1".into(),
        &limits,
    )
    .unwrap();
    McpBinding::new(
        server,
        hash_bytes(b"resource"),
        McpBindingKind::Resource {
            uri: "file:///source".into(),
        },
        &limits,
    )
    .unwrap()
}

struct Cancelled<'a>(&'a mut usize);

impl McpConnection for Cancelled<'_> {
    fn descriptor(&self) -> &JsonDocument {
        panic!("cancelled connection inspected")
    }

    fn invoke<'a>(&'a mut self, _: McpRequest) -> crate::mcp::McpAttemptFuture<'a> {
        panic!("cancelled connection used")
    }

    fn close(&mut self) -> crate::mcp::McpFuture<'_, ()> {
        Box::pin(async move {
            *self.0 += 1;
            Ok(())
        })
    }
}

#[actix::test]
async fn expired_processing_after_negotiation_closes_without_inspection_or_send() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let scope = step::tests::root_state(&runtime, &lease).await;
    let binding = resource();
    let record = &scope.nodes[&"review".parse::<crate::Identifier>().unwrap()];
    let call = action(&runtime, &lease, &scope, record, &binding);
    let token = Arc::new(McpCancellation::new());
    let mut closed = 0;
    let before = runtime.store.inspection_position().await.unwrap();
    processing::DEADLINE
        .scope(std::time::Instant::now(), async {
            let connection = Box::new(Cancelled(&mut closed));
            let error = prepared(&call)
                .finish_connection(Ok(Ok(connection)), &token)
                .await
                .unwrap_err();
            assert_eq!(error.code(), FailureCode::Budget);
        })
        .await;
    assert_eq!(closed, 1);
    assert_eq!(runtime.store.inspection_position().await.unwrap(), before);
}

#[actix::test]
async fn expired_or_fenced_negotiation_closes_any_returned_handle_without_invocation() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let scope = step::tests::root_state(&runtime, &lease).await;
    let binding = resource();
    let mut record = scope.nodes[&"review".parse::<crate::Identifier>().unwrap()].clone();
    record.payload = replace(&record.payload, [("deadline_ms", Value::Integer(1037))]).unwrap();
    let call = action(&runtime, &lease, &scope, &record, &binding);
    let token = Arc::new(McpCancellation::new());
    assert_eq!(prepared(&call).connect_timeout(&token).await.unwrap(), 37);
    record.payload = replace(&record.payload, [("deadline_ms", Value::Integer(1000))]).unwrap();
    let call = action(&runtime, &lease, &scope, &record, &binding);
    let send = prepared(&call);
    assert_eq!(
        send.connect_timeout(&token).await.unwrap_err().code(),
        FailureCode::Timeout
    );
    token.cancel();
    let mut closed = 0;
    let connection = Box::new(Cancelled(&mut closed));
    assert_eq!(
        send.finish_connection(Ok(Ok(connection)), &token)
            .await
            .unwrap_err()
            .code(),
        StoreError::Fenced.code()
    );
    assert_eq!(closed, 1);
    assert_eq!(
        send.finish_connection(Err(McpDelivery::NotSent), &token)
            .await
            .unwrap_err()
            .code(),
        StoreError::Fenced.code()
    );
    assert_eq!(remaining_timeout(&runtime, 1000, 999).await.unwrap(), 0);
    assert_eq!(remaining_timeout(&runtime, 1100, 1150).await.unwrap(), 50);
}

fn prepared<'a>(call: &'a Call<'a>) -> Dispatch<'a> {
    let params = object([("uri", Value::Text("file:///source".into()))]).unwrap();
    let attempt_id = AttemptId::new(call.invocation, 1, &call.runtime.config.limits)
        .unwrap()
        .to_string();
    let payload = object([
        ("params", params.clone()),
        ("method", Value::Text("resources/read".into())),
        ("requested_uri", Value::Text("file:///source".into())),
        (
            "encoded_request",
            Value::Bytes(br#"{"uri":"file:///source"}"#.to_vec()),
        ),
    ])
    .unwrap();
    let attempt = StoredRecord {
        key: key(RecordFamily::Attempt, &attempt_id),
        payload,
        revision: 1,
        final_record: false,
    };
    let settings = Settings {
        parameters: params,
        policy: McpPolicy::default(),
        effective: ExecutionLimits::new().with_attempt_timeout_ms(100).unwrap(),
    };
    Dispatch {
        call,
        settings,
        attempt,
        attempt_id,
        influence: Default::default(),
    }
}

fn action<'a>(
    runtime: &'a Arc<Runtime>,
    lease: &'a RunLease,
    scope: &'a ScopeState,
    record: &'a StoredRecord,
    binding: &'a McpBinding,
) -> Call<'a> {
    let node = scope
        .definition
        .fields()
        .nodes
        .iter()
        .find(|n| n.id().as_str() == "review")
        .unwrap();
    Call {
        response_sequence: None,
        runtime,
        lease,
        scope,
        node,
        record,
        binding,
        binding_id: binding.digest(&runtime.config.limits).unwrap(),
        invocation: record.key.id.parse().unwrap(),
    }
}

#[actix::test]
async fn dispatch_rechecks_each_frozen_input_before_authorizing_the_wire_request() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let scope = step::tests::root_state(&runtime, &lease).await;
    let binding = resource();
    let record = &scope.nodes[&"review".parse::<crate::Identifier>().unwrap()];
    let call = action(&runtime, &lease, &scope, record, &binding);
    let mut send = prepared(&call);
    send.verify().await.unwrap();
    send.authorize().unwrap();
    let saved = send.attempt.payload.clone();
    for field in ["method", "params", "requested_uri"] {
        send.attempt.payload = replace(&saved, [(field, Value::Text("different".into()))]).unwrap();
        assert_eq!(send.verify().await.unwrap_err().code(), FailureCode::Digest);
    }
    for encoded in [Value::Null, Value::Bytes(b"{}".to_vec())] {
        send.attempt.payload = replace(&saved, [("encoded_request", encoded)]).unwrap();
        assert!(send.authorize().is_err());
    }
    send.attempt.payload = saved;
    send.settings.parameters = Value::Null;
    assert_eq!(send.verify().await.unwrap_err().code(), FailureCode::Digest);
    let token = McpCancellation::new();
    assert_eq!(send.connect_timeout(&token).await.unwrap(), 100);
    token.cancel();
    assert_eq!(
        send.connect_timeout(&token).await.unwrap_err().code(),
        StoreError::Fenced.code()
    );
}

#[actix::test]
async fn changed_policy_closes_an_open_generation_before_another_dispatch_can_proceed() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let scope = step::tests::root_state(&runtime, &lease).await;
    let binding = resource();
    let mut record = scope.nodes[&"review".parse::<crate::Identifier>().unwrap()].clone();
    let mut waits = vec![];
    for (version, progress) in [("one", true), ("one", false), ("two", true)] {
        let policy = McpPolicy {
            approval_authority: Some("reviewer".into()),
            policy_version: version.into(),
            ..Default::default()
        };
        let call = action(&runtime, &lease, &scope, &record, &binding);
        let send = prepared(&call);
        assert_eq!(send.gate(&policy).await.unwrap(), Some(progress));
        if progress {
            assert_eq!(
                send.connect_timeout(&McpCancellation::new())
                    .await
                    .unwrap_err()
                    .code(),
                StoreError::Conflict.code()
            );
        }
        record = runtime
            .store
            .record(lease.run_id(), &record.key)
            .await
            .unwrap();
        waits.push(string(&record.payload, "approval_wait").unwrap());
    }
    assert_eq!(waits[0], waits[1]);
    assert_ne!(waits[0], waits[2]);
    for (index, state, generation) in [(0, "cancelled", 0), (2, "open", 1)] {
        let wait = runtime
            .store
            .record(lease.run_id(), &key(RecordFamily::Wait, &waits[index]))
            .await
            .unwrap();
        assert_eq!(wait.final_record, index == 0);
        assert_eq!(string(&wait.payload, "state").unwrap(), state);
        assert_eq!(number(&wait.payload, "generation").unwrap(), generation);
    }
}
