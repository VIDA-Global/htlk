use super::*;
use htlk_executable::{McpTransport, ServerIdentity};

fn resource(limits: &Limits) -> McpBinding {
    let server = ServerIdentity::new(
        "docs".into(),
        McpTransport::Stdio,
        "peer".into(),
        "1".into(),
        limits,
    )
    .unwrap();
    McpBinding::new(
        server,
        hash_bytes(b"catalog"),
        McpBindingKind::Resource {
            uri: "file:///doc".into(),
        },
        limits,
    )
    .unwrap()
}

#[actix::test]
async fn matching_input_does_not_authorize_a_different_server_or_the_reverse() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let mut saved = records(&runtime, &lease).await;
    let limits = &runtime.config.limits;
    let binding = resource(limits);
    let server = binding.server().digest(limits).unwrap();
    let input = hash_bytes(b"input");
    let text = |d: Digest| Value::Text(d.to_string());
    saved.invocation.payload =
        replace(&saved.invocation.payload, [("input_hash", text(input))]).unwrap();
    for (peer, args) in [(server, input), (input, input), (server, server)] {
        saved.attempt.payload =
            object([("server_digest", text(peer)), ("input_hash", text(args))]).unwrap();
        let result = saved.request_identity(&binding, limits);
        if peer == server && args == input {
            result.unwrap();
        } else {
            assert_eq!(result.unwrap_err().code(), FailureCode::Digest);
        }
    }
}

#[actix::test]
async fn dispatch_requires_exact_protocol_and_recovery_requires_explicit_consent() {
    let (runtime, context, lease, _) = step::tests::waiting_run().await;
    let mut saved = records(&runtime, &lease).await;
    let limits = &runtime.config.limits;
    let root = step::tests::root_state(&runtime, &lease).await;
    let executable = runtime.admitted(saved.header.fingerprint).await.unwrap();
    let binding = resource(limits);
    let claimed = claim(&runtime, &lease, &saved, &binding).await;
    protect(&mut saved, claimed.origin.attempt_id);
    let recovery = Recovery {
        runtime: &runtime,
        records: &saved,
        claimed: &claimed,
        executable: &executable,
        binding: &binding,
        scope_definition: &root.definition,
        scope_id: root.id,
        execution_context: root.context,
        params: saved.params(limits).unwrap(),
    };
    recovery.check_dispatch().unwrap();
    check_protection(&recovery, &context).await;
    assert!(recovery.eligible().await.is_err(), "missing reservation");
    check_reservation(&recovery, &lease).await;
    let mut changed = records(&runtime, &lease).await;
    changed.attempt = saved.attempt.clone();
    for change in [
        ("attempt_id", Value::Null),
        ("dispatch_protocol_key", Value::Text("other".into())),
        ("dispatch_deduplication", Value::Bool(false)),
    ] {
        changed.invocation.payload = replace(&saved.invocation.payload, [change]).unwrap();
        let denied = Recovery {
            records: &changed,
            execution_context: context.clone(),
            ..recovery
        };
        assert_eq!(
            denied.check_dispatch().unwrap_err().code(),
            StoreError::Conflict.code()
        );
    }
}

async fn check_reservation(recovery: &Recovery<'_>, lease: &RunLease) {
    let origin = &recovery.claimed.origin;
    let runtime = recovery.runtime;
    let id = origin.attempt_id;
    let own = origin.invocation_id.to_string();
    for (index, (state, invocation, closed)) in [
        ("outstanding", "other", false),
        ("released", own.as_str(), false),
        ("outstanding", own.as_str(), false),
        ("outstanding", own.as_str(), true),
    ]
    .into_iter()
    .enumerate()
    {
        let payload = object([
            ("state", Value::Text(state.into())),
            ("invocation_id", Value::Text(invocation.into())),
        ])
        .unwrap();
        let mut write = insert(RecordFamily::Reservation, id, payload, closed);
        if index != 0 {
            write.expected_revision = Some(
                runtime
                    .store
                    .record(lease.run_id(), &write.key)
                    .await
                    .unwrap()
                    .revision,
            );
        }
        step::commit(
            runtime,
            lease,
            format!("reserve-{index}"),
            vec![write],
            None,
        )
        .await
        .unwrap();
        let result = recovery.eligible().await;
        if index == 2 {
            assert_eq!(result.unwrap(), 1100);
        } else {
            assert_eq!(result.unwrap_err().code(), StoreError::Conflict.code());
        }
    }
}

#[actix::test]
async fn resource_recovery_requires_matching_method_parameters_and_original_uri() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let mut saved = records(&runtime, &lease).await;
    let root = step::tests::root_state(&runtime, &lease).await;
    let executable = runtime.admitted(saved.header.fingerprint).await.unwrap();
    let binding = resource(&runtime.config.limits);
    let claimed = claim(&runtime, &lease, &saved, &binding).await;
    saved.invocation.payload =
        replace(&saved.invocation.payload, [("inputs", object([]).unwrap())]).unwrap();
    let uri = "file:///doc";
    let read = "resources/read";
    for (method, parameter, requested) in [
        (read, uri, uri),
        ("tools/call", uri, uri),
        (read, "file:///other", uri),
        (read, uri, "file:///other"),
    ] {
        saved.attempt.payload = object([
            ("method", Value::Text(method.into())),
            ("requested_uri", Value::Text(requested.into())),
        ])
        .unwrap();
        let params = object([("uri", Value::Text(parameter.into()))]).unwrap();
        let recovery = Recovery {
            runtime: &runtime,
            records: &saved,
            claimed: &claimed,
            executable: &executable,
            binding: &binding,
            scope_definition: &root.definition,
            scope_id: root.id,
            execution_context: root.context.clone(),
            params: &params,
        };
        let result = recovery.check_request(&root).await;
        if (method, parameter, requested) == (read, uri, uri) {
            result.unwrap();
        } else {
            assert_eq!(result.unwrap_err().code(), FailureCode::Digest);
        }
    }
}

async fn claim(
    runtime: &Runtime,
    lease: &RunLease,
    saved: &Records,
    binding: &McpBinding,
) -> McpGraphAttempt {
    let limits = &runtime.config.limits;
    let invocation_id = saved.invocation.key.id.parse().unwrap();
    let attempt_id = AttemptId::new(invocation_id, 1, limits).unwrap();
    McpGraphAttempt {
        namespace: runtime
            .store
            .inspection_position()
            .await
            .unwrap()
            .namespace()
            .into(),
        origin: McpOperationOrigin {
            run_id: lease.run_id().clone(),
            invocation_id,
            attempt_id,
        },
        executable: saved.header.fingerprint,
        binding: binding.digest(limits).unwrap(),
        request_digest: hash_bytes(b"request"),
        dispatch_fence: lease.fence(),
        deadline_ms: 1100,
    }
}

async fn check_protection(recovery: &Recovery<'_>, context: &HostContext) {
    let limits = &recovery.runtime.config.limits;
    let labels = SecurityLabels::new(
        ["scope", "invocation", "attempt", "result"]
            .map(str::to_owned)
            .into(),
        limits,
    )
    .unwrap();
    assert_eq!(recovery.records.protection(limits).unwrap(), labels);
    assert_eq!(
        recovery.include_response(labels.clone()).await.unwrap(),
        labels
    );
    assert_eq!(
        recovery.authorize(context).await.unwrap_err().code(),
        FailureCode::Policy
    );
}

fn protect(saved: &mut Records, attempt_id: AttemptId) {
    let labels = |s: &str| Value::Array(vec![Value::Text(s.into())]);
    let protocol = Value::Text("token".into());
    saved.scope.payload = replace(
        &saved.scope.payload,
        [("influence_labels", labels("scope"))],
    )
    .unwrap();
    saved.invocation.payload = replace(
        &saved.invocation.payload,
        [
            ("influence_labels", labels("invocation")),
            ("attempt_id", Value::Text(attempt_id.to_string())),
            ("dispatch_protocol_key", protocol.clone()),
            ("dispatch_deduplication", Value::Bool(true)),
        ],
    )
    .unwrap();
    saved.attempt.payload = replace(
        &saved.attempt.payload,
        [
            ("influence_labels", labels("attempt")),
            ("result_labels", labels("result")),
            ("dispatch_state", Value::Text("possibly_sent".into())),
            ("protocol_key", protocol),
            ("deduplication", Value::Bool(true)),
        ],
    )
    .unwrap();
}
