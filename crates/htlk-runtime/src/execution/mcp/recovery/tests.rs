use super::*;
use crate::execution::{control, step};
use crate::failure::RuntimeFailure;
use crate::mcp::{McpOutcome, client::McpRpcError};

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
