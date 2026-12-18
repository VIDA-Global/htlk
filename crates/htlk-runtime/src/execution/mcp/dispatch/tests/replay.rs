use super::*;
mod recorded;
use crate::mcp::{McpAdapter, McpFuture, McpRunContext};
use htlk_executable::{NodeFields, RetryPolicy};

struct Adapter;

impl McpAdapter for Adapter {
    fn descriptor<'a>(
        &'a self,
        _: &'a McpBinding,
        _: &'a McpRunContext,
        _: &Limits,
    ) -> McpFuture<'a, JsonDocument> {
        panic!("unexpected discovery during recovery")
    }

    fn invoke<'a>(
        &'a self,
        _: &'a McpBinding,
        _: &'a McpRunContext,
        _: McpRequest,
    ) -> McpFuture<'a, Vec<u8>> {
        panic!("unexpected send during recovery")
    }

    fn deduplication(
        &self,
        binding: &McpBinding,
        _: InvocationId,
        _: &Value,
        _: &Limits,
    ) -> Result<Option<McpDeduplication>, RuntimeFailure> {
        if matches!(binding.kind(), McpBindingKind::Resource { .. }) {
            return Ok(Some(McpDeduplication::Protocol));
        }
        Ok(Some(McpDeduplication::Argument {
            name: "key".into(),
            value: Value::Integer(7),
        }))
    }
}

#[actix::test]
async fn retries_advance_positive_attempt_numbers_but_reuse_the_invocation_effect_key() {
    let (mut runtime, context, lease, wait) = step::tests::waiting_run().await;
    Arc::get_mut(&mut runtime).unwrap().mcp = Some(Arc::new(Adapter));
    let scope = step::tests::root_state(&runtime, &lease).await;
    let binding = resource();
    let mut record = scope.nodes[&"review".parse::<crate::Identifier>().unwrap()].clone();
    let run = lease.run_id();
    let before = runtime.store.run_header(lease.run_id()).await.unwrap();
    for invalid in [Value::Integer(0), Value::Integer(-1), Value::Bool(false)] {
        record.payload = replace(&record.payload, [("attempt_number", invalid)]).unwrap();
        let call = action(&runtime, &lease, &scope, &record, &binding);
        let error = call.prepare(prepared(&call).settings, 2).await.unwrap_err();
        assert_eq!(error.code(), FailureCode::Invariant);
    }
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        before
    );
    record.payload = replace(&record.payload, [("attempt_number", Value::Null)]).unwrap();
    let limits = &runtime.config.limits;
    let invocation: InvocationId = record.key.id.parse().unwrap();
    let effect = invocation.effect_key(limits).unwrap().to_string();
    for number in 1..=2 {
        let call = action(&runtime, &lease, &scope, &record, &binding);
        assert!(call.prepare(prepared(&call).settings, 2).await.unwrap());
        let id = AttemptId::new(invocation, number, limits).unwrap();
        let attempt = runtime
            .store
            .record(run, &key(RecordFamily::Attempt, id))
            .await
            .unwrap();
        assert_eq!(string(&attempt.payload, "protocol_key").unwrap(), effect);
        assert_eq!(
            field(&attempt.payload, "number").unwrap(),
            &Value::Integer(number as i64)
        );
        assert_eq!(
            string(&attempt.payload, "dispatch_state").unwrap(),
            "prepared"
        );
        assert_eq!(
            field(&attempt.payload, "encoded_request").unwrap(),
            &Value::Bytes(br#"{"uri":"file:///source"}"#.to_vec())
        );
        record = runtime.store.record(run, &record.key).await.unwrap();
        assert_eq!(
            string(&record.payload, "attempt_id").unwrap(),
            id.to_string()
        );
    }
    check_inspection(runtime, context, lease, wait, invocation).await;
}

async fn check_inspection(
    runtime: Arc<Runtime>,
    context: crate::HostContext,
    lease: RunLease,
    wait: crate::identity::WaitId,
    invocation: InvocationId,
) {
    let inspect = || runtime.inspect_node(&context, lease.run_id(), invocation);
    let prepared = inspect().await.unwrap();
    let [first, second] = prepared.attempts.as_slice() else {
        panic!("missing retries")
    };
    assert_eq!((first.number, second.number), (1, 2));
    for attempt in [first, second] {
        assert_eq!(attempt.method, "resources/read");
        assert_eq!(attempt.validation, None);
        assert_eq!(attempt.delivery, None);
        assert_eq!(attempt.replay_authorized, None);
    }
    step::tests::accept_reply(&runtime, &context, &lease, wait).await;
    step::tests::assert_completed_reply(runtime.clone(), context.clone(), lease.clone(), wait)
        .await;
    let completed = inspect().await.unwrap();
    assert_eq!(completed.attempts[0].validation, None);
    assert_eq!(
        completed.attempts[1].validation.as_deref(),
        Some("accepted")
    );
}

#[actix::test]
async fn cancellation_before_dispatch_never_polls_the_provider() {
    let signal = McpCancellation::new();
    signal.cancel();
    let result = bounded(&signal, 100, 10, async { panic!("provider polled") }).await;
    assert_eq!(result, Err(McpDelivery::NotSent));
}

fn retry_node(binding: Digest, original: &Node) -> Node {
    let limits = Limits::default();
    let retry = RetryPolicy::new(2, vec!["MCP_TRANSPORT".into()], vec![50], &limits).unwrap();
    let mut fields = NodeFields::new(original.id().clone(), Operation::Mcp { binding, retry });
    fields.outputs = original.fields().outputs.clone();
    Node::new(fields, &limits).unwrap()
}

#[actix::test]
async fn only_reverified_deduplication_permits_delayed_replay_of_uncertain_effects() {
    for (argument, saved) in [(7, 7), (8, 7), (7, 8)] {
        let (mut runtime, _, lease, _) = step::tests::waiting_run().await;
        Arc::get_mut(&mut runtime).unwrap().mcp = Some(Arc::new(Adapter));
        let scope = step::tests::root_state(&runtime, &lease).await;
        let binding = test_tool(&runtime.config.limits);
        let record = &scope.nodes[&"review".parse::<crate::Identifier>().unwrap()];
        let mut call = action(&runtime, &lease, &scope, record, &binding);
        let node = retry_node(call.binding_id, call.node);
        call.node = &node;
        let mut attempt = prepared(&call).attempt;
        let arguments = object([("key", Value::Integer(argument))]).unwrap();
        let dedup = object([
            ("mechanism", Value::Text("argument".into())),
            ("name", Value::Text("key".into())),
            ("value", Value::Integer(saved)),
        ])
        .unwrap();
        attempt.payload = object([
            ("params", object([("arguments", arguments)]).unwrap()),
            ("deduplication", dedup),
            ("number", Value::Integer(1)),
        ])
        .unwrap();
        call.uncertain(&attempt, McpPolicy::default())
            .await
            .unwrap();
        let key = key(
            RecordFamily::Observation,
            format!("{}:decision", attempt.key.id),
        );
        let decision = runtime.store.record(lease.run_id(), &key).await.unwrap();
        let safe = argument == 7 && saved == 7;
        assert_eq!(
            field(&decision.payload, "replay_authorized").unwrap(),
            &Value::Bool(safe)
        );
        let current = runtime
            .store
            .record(lease.run_id(), &record.key)
            .await
            .unwrap();
        if safe {
            assert_eq!(number(&current.payload, "retry_at").unwrap(), 1050);
            call.record = &current;
            assert!(!call.advance(2).await.unwrap());
            let mut due = runtime
                .store
                .record(lease.run_id(), &record.key)
                .await
                .unwrap();
            assert_eq!(due, current);
            due.payload = replace(&current.payload, [("retry_at", Value::Integer(1000))]).unwrap();
            call.record = &due;
            assert!(!call.delayed().await.unwrap());
        } else {
            assert!(current.final_record);
            assert_eq!(
                string(&decision.payload, "failure_code").unwrap(),
                "E_EFFECT_UNCERTAIN"
            );
        }
    }
}
