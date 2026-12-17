use super::*;
mod authority;
use crate::execution::{control, step};
use crate::failure::RuntimeFailure;
use crate::mcp::{McpOutcome, client::McpRpcError};

#[actix::test]
async fn recovery_recomputes_the_attempt_from_its_exact_invocation_and_positive_ordinal() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let limits = &runtime.config.limits;
    let mut saved = records(&runtime, &lease).await;
    let invocation_id = saved.invocation.key.id.parse().unwrap();
    let origin = McpOperationOrigin {
        run_id: lease.run_id().clone(),
        invocation_id,
        attempt_id: AttemptId::new(invocation_id, 2, limits).unwrap(),
    };
    let other =
        InvocationId::new(saved.header.root_scope, &"other".parse().unwrap(), limits).unwrap();
    for (invocation, ordinal) in [
        (other, 2),
        (invocation_id, -1),
        (invocation_id, 0),
        (invocation_id, 1),
        (invocation_id, 2),
    ] {
        saved.attempt.payload = object([
            ("invocation_id", Value::Text(invocation.to_string())),
            ("number", Value::Integer(ordinal)),
        ])
        .unwrap();
        let check = saved.attempt_identity(&origin, limits);
        if invocation == invocation_id && ordinal == 2 {
            check.unwrap();
        } else {
            assert_eq!(check.unwrap_err().code(), FailureCode::Digest);
        }
    }
}

#[actix::test]
async fn recovery_binds_the_local_node_and_attempt_to_the_live_store_owner() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let limits = &runtime.config.limits;
    let mut saved = records(&runtime, &lease).await;
    let scope = step::tests::root_state(&runtime, &lease).await;
    let node = &scope.definition.fields().nodes[0];
    saved.invocation = scope.nodes[node.id()].clone();
    let invocation_id = saved.invocation.key.id.parse().unwrap();
    let attempt_id = AttemptId::new(invocation_id, 1, limits).unwrap();
    let mut claim = McpGraphAttempt {
        namespace: runtime
            .store
            .inspection_position()
            .await
            .unwrap()
            .namespace()
            .to_owned(),
        origin: McpOperationOrigin {
            run_id: lease.run_id().clone(),
            invocation_id,
            attempt_id,
        },
        executable: saved.header.fingerprint,
        binding: hash_bytes(b"binding"),
        request_digest: hash_bytes(b"request"),
        dispatch_fence: lease.fence(),
        deadline_ms: 1400,
    };
    let verify = |claim: &McpGraphAttempt| {
        saved.node_identity(scope.id, node, claim, claim.executable, limits)
    };
    verify(&claim).unwrap();
    claim.origin.invocation_id =
        InvocationId::new(scope.id, &"other".parse().unwrap(), limits).unwrap();
    assert_eq!(verify(&claim).unwrap_err().code(), FailureCode::Digest);
    claim.origin.invocation_id = invocation_id;
    assert_eq!(owner(&runtime, &lease, &claim).await.unwrap(), saved.header);
    claim.namespace.push('0');
    assert_eq!(
        owner(&runtime, &lease, &claim).await.unwrap_err().code(),
        FailureCode::Digest
    );
    claim.namespace.pop();
    let next = runtime
        .store
        .acquire(lease.run_id(), lease.owner().into(), 10000, 12000)
        .await
        .unwrap();
    assert_eq!(
        owner(&runtime, &lease, &claim).await.unwrap_err().code(),
        StoreError::Fenced.code()
    );
    assert_eq!(
        owner(&runtime, &next, &claim).await.unwrap().fence,
        next.fence()
    );
}

#[actix::test]
async fn saved_dispatch_cannot_be_retargeted_even_when_the_params_are_identical() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let mut saved = records(&runtime, &lease).await;
    let limits = &runtime.config.limits;
    let invocation_id = saved.invocation.key.id.parse().unwrap();
    let origin = McpOperationOrigin {
        run_id: lease.run_id().clone(),
        invocation_id,
        attempt_id: AttemptId::new(invocation_id, 1, limits).unwrap(),
    };
    let executable = saved.header.fingerprint;
    let binding = hash_bytes(b"binding");
    let payload = object([
        ("method", Value::Text("tools/call".into())),
        ("encoded_request", Value::Bytes(b"{}".to_vec())),
        ("protocol_key", Value::Text("first".into())),
        ("owner_fence", Value::Integer(lease.fence())),
        ("dispatch_deadline_ms", Value::Integer(1400)),
    ])
    .unwrap();
    saved.attempt.payload = payload.clone();
    let claim = attempt_reference(
        origin,
        executable,
        binding,
        saved.dispatch().unwrap(),
        &payload,
        limits,
    )
    .unwrap();
    assert_eq!(claim.dispatch_fence, lease.fence());
    assert_eq!(claim.deadline_ms, 1400);
    let verify = |saved: &Records, executable, binding| {
        saved.verify_dispatch(
            &claim,
            executable,
            binding,
            saved.dispatch().unwrap(),
            limits,
        )
    };
    verify(&saved, executable, binding).unwrap();
    for (graph, tool) in [(binding, binding), (executable, executable)] {
        assert_eq!(
            verify(&saved, graph, tool).unwrap_err().code(),
            FailureCode::Digest
        );
    }
    for change in [
        ("method", Value::Text("resources/read".into())),
        ("encoded_request", Value::Bytes(b"{ }".to_vec())),
        ("protocol_key", Value::Text("second".into())),
        ("owner_fence", Value::Integer(lease.fence() + 1)),
        ("dispatch_deadline_ms", Value::Integer(1401)),
    ] {
        saved.attempt.payload = replace(&payload, [change]).unwrap();
        assert_eq!(
            verify(&saved, executable, binding).unwrap_err().code(),
            FailureCode::Digest
        );
    }
}

#[actix::test]
async fn recovery_checks_the_complete_wire_length_before_saving_success_or_error() {
    let (mut runtime, _, _, _) = step::tests::waiting_run().await;
    Arc::get_mut(&mut runtime)
        .unwrap()
        .config
        .limits
        .max_document_bytes = 4096;
    let delivery = McpDelivery::ResponseReceived;
    for size in [512, 513] {
        let raw = format!("{{}}{}", " ".repeat(size - 2)).into_bytes();
        let outcome = McpOutcome {
            delivery,
            result: Ok(raw.clone()),
        };
        let success = saved_response(&runtime, outcome, None);
        let rpc = r#"{"code":-32603,"message":"@"}"#;
        let bytes = rpc
            .replace('@', &"x".repeat(size + 1 - rpc.len()))
            .into_bytes();
        let error = McpRpcError::from_bytes(&bytes, &runtime.config.limits).unwrap();
        let failed = McpOutcome {
            delivery,
            result: Err(RuntimeFailure::new(FailureCode::McpProtocol)),
        };
        let failure = saved_response(&runtime, failed, Some(error));
        for (result, name, original) in [(success, "raw", raw), (failure, "protocol_error", bytes)]
        {
            if size == 512 {
                assert_eq!(
                    field(&result.unwrap(), name).unwrap(),
                    &Value::Bytes(original)
                );
            } else {
                assert_eq!(result.unwrap_err().code(), FailureCode::McpProtocol);
            }
        }
    }
}

async fn records(runtime: &Runtime, lease: &RunLease) -> Records {
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let mut scope = runtime
        .store
        .record(lease.run_id(), &key(RecordFamily::Scope, header.root_scope))
        .await
        .unwrap();
    let mut invocation = control::all(runtime, lease, RecordFamily::Invocation)
        .await
        .unwrap()
        .remove(0);
    for (row, deadline) in [(&mut scope, 1700), (&mut invocation, 1400)] {
        row.payload = replace(
            &row.payload,
            [
                ("status", Value::Text("active".into())),
                ("deadline_ms", Value::Integer(deadline)),
            ],
        )
        .unwrap();
    }
    let attempt = StoredRecord {
        key: key(RecordFamily::Attempt, hash_bytes(b"attempt")),
        revision: 1,
        final_record: false,
        payload: object([
            ("params", object([]).unwrap()),
            ("encoded_request", Value::Bytes(b"{}".to_vec())),
        ])
        .unwrap(),
    };
    Records {
        header,
        scope,
        invocation,
        attempt,
    }
}

#[actix::test]
async fn only_a_strict_successor_can_recover_exact_request_bytes() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let mut saved = records(&runtime, &lease).await;
    let limits = &runtime.config.limits;
    for fence in [-1, 0, lease.fence(), lease.fence() + 1] {
        assert_eq!(
            saved.successor(&lease, fence, limits).unwrap_err().code(),
            StoreError::Fenced.code()
        );
    }
    let next = runtime
        .store
        .acquire(lease.run_id(), "next".into(), 10000, 12000)
        .await
        .unwrap();
    let (principal, params) = saved.successor(&next, lease.fence(), limits).unwrap();
    assert_eq!(principal.principal(), "alice");
    assert_eq!(params, &object([]).unwrap());
    for bytes in [
        Value::Text("{}".into()),
        Value::Bytes(b"{ }".to_vec()),
        Value::Bytes(b"[]".to_vec()),
    ] {
        saved.attempt.payload =
            replace(&saved.attempt.payload, [("encoded_request", bytes)]).unwrap();
        assert_eq!(
            saved
                .successor(&next, lease.fence(), limits)
                .unwrap_err()
                .code(),
            FailureCode::Digest
        );
    }
}

#[actix::test]
async fn recovery_deadlines_include_every_live_ancestor_and_require_a_root() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let Records {
        header,
        mut scope,
        mut invocation,
        ..
    } = records(&runtime, &lease).await;
    let mut seen = BTreeSet::new();
    assert_eq!(
        active_deadline(&runtime, &header, invocation.clone(), scope.clone())
            .await
            .unwrap(),
        1400
    );
    let deadline = |inv: &StoredRecord, s: &StoredRecord, seen: &mut BTreeSet<_>, bound| {
        ancestry_deadline(inv, s, seen, bound)
    };
    assert_eq!(
        deadline(&invocation, &scope, &mut seen, 2000).unwrap(),
        1400
    );
    assert_eq!(
        deadline(&invocation, &scope, &mut seen, 2000)
            .unwrap_err()
            .code(),
        FailureCode::Digest
    );
    let mut full = (0..1024).map(|i| i.to_string()).collect();
    assert_eq!(
        deadline(&invocation, &scope, &mut full, 2000)
            .unwrap_err()
            .code(),
        FailureCode::Digest
    );
    invocation.payload =
        replace(&invocation.payload, [("deadline_ms", Value::Integer(1800))]).unwrap();
    for (bound, expected) in [(1500, 1500), (2000, 1700)] {
        assert_eq!(
            deadline(&invocation, &scope, &mut BTreeSet::new(), bound).unwrap(),
            expected
        );
    }
    for (node, group) in [(true, false), (false, true)] {
        invocation.final_record = node;
        scope.final_record = group;
        assert_eq!(
            ensure_active(&invocation, &scope).unwrap_err().code(),
            StoreError::Terminal.code()
        );
    }
    scope.final_record = false;
    scope.key.id = "detached".into();
    assert_eq!(
        active_deadline(&runtime, &header, invocation, scope)
            .await
            .unwrap_err()
            .code(),
        FailureCode::Digest
    );
}

#[actix::test]
async fn only_a_received_unambiguous_payload_is_recoverable() {
    let (runtime, _, _, _) = step::tests::waiting_run().await;
    let rpc = || {
        McpRpcError::from_bytes(
            br#"{"code":-32603,"message":"protected"}"#,
            &runtime.config.limits,
        )
        .unwrap()
    };
    let success = |delivery| McpOutcome {
        delivery,
        result: Ok(b"{}".to_vec()),
    };
    for delivery in [McpDelivery::NotSent, McpDelivery::PossiblySent] {
        assert_eq!(
            saved_response(&runtime, success(delivery), None)
                .unwrap_err()
                .code(),
            FailureCode::McpProtocol
        );
    }
    let delivery = McpDelivery::ResponseReceived;
    assert_eq!(
        saved_response(&runtime, success(delivery), Some(rpc()))
            .unwrap_err()
            .code(),
        FailureCode::McpProtocol
    );
    let failed = McpOutcome {
        delivery,
        result: Err(RuntimeFailure::new(FailureCode::McpProtocol)),
    };
    let payload = saved_response(&runtime, failed, Some(rpc())).unwrap();
    assert_eq!(
        field(&payload, "protocol_error").unwrap(),
        &Value::Bytes(rpc().as_bytes().to_vec())
    );
    assert!(map(&payload).unwrap().get("raw").is_none());
}
