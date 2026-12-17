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
        _: &McpBinding,
        _: InvocationId,
        _: &Value,
        _: &Limits,
    ) -> Result<Option<McpDeduplication>, RuntimeFailure> {
        Ok(Some(McpDeduplication::Argument {
            name: "key".into(),
            value: Value::Integer(7),
        }))
    }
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
