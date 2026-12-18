use super::*;
use crate::mcp::{McpAdapter, McpFuture, McpRunContext};
use std::sync::Mutex;

struct Provider {
    descriptor: JsonDocument,
    requests: Mutex<Vec<McpRequest>>,
}

impl McpAdapter for Provider {
    fn descriptor<'a>(
        &'a self,
        _: &'a McpBinding,
        _: &'a McpRunContext,
        _: &Limits,
    ) -> McpFuture<'a, JsonDocument> {
        Box::pin(async { Ok(self.descriptor.clone()) })
    }

    fn invoke<'a>(
        &'a self,
        _: &'a McpBinding,
        _: &'a McpRunContext,
        request: McpRequest,
    ) -> McpFuture<'a, Vec<u8>> {
        Box::pin(async move {
            self.requests.lock().unwrap().push(request);
            Ok(br#"{"contents":[{"uri":"file:///source","text":"ok"}]}"#.to_vec())
        })
    }

    fn deduplication(
        &self,
        _: &McpBinding,
        _: InvocationId,
        _: &Value,
        _: &Limits,
    ) -> Result<Option<McpDeduplication>, RuntimeFailure> {
        Ok(Some(McpDeduplication::Protocol))
    }
}

fn provider(matches: bool) -> (Arc<Provider>, McpBinding) {
    let limits = &Limits::default();
    let descriptor =
        JsonDocument::new(br#"{"name":"source","uri":"file:///source"}"#, limits).unwrap();
    let mut binding = resource();
    if matches {
        binding = McpBinding::new(
            binding.server().clone(),
            descriptor.digest(),
            binding.kind().clone(),
            limits,
        )
        .unwrap();
    }
    let provider = Arc::new(Provider {
        descriptor,
        requests: Mutex::new(vec![]),
    });
    (provider, binding)
}

#[actix::test]
async fn only_a_matching_negotiated_descriptor_can_spend_a_call_and_send_the_frozen_key() {
    for matches in [false, true] {
        let (mut runtime, context, lease, _) = step::tests::waiting_run().await;
        let (provider, binding) = provider(matches);
        Arc::get_mut(&mut runtime).unwrap().mcp = Some(provider.clone());
        let lifetime = Arc::new(McpCancellation::new());
        runtime.mcp_control.execution(&lease, &lifetime).unwrap();
        let scope = step::tests::root_state(&runtime, &lease).await;
        let record = &scope.nodes[&"review".parse::<crate::Identifier>().unwrap()];
        let call = action(&runtime, &lease, &scope, record, &binding);
        assert!(call.prepare(prepared(&call).settings, 1).await.unwrap());
        let frozen = runtime
            .store
            .record(lease.run_id(), &record.key)
            .await
            .unwrap();
        let call = action(&runtime, &lease, &scope, &frozen, &binding);
        assert!(call.dispatch(prepared(&call).settings).await.unwrap());
        let run = runtime.inspect_run(&context, lease.run_id()).await.unwrap();
        assert_eq!(
            field(&run.usage, "calls_spent").unwrap(),
            &Value::Integer(i64::from(matches))
        );
        let view = runtime
            .inspect_node(&context, lease.run_id(), call.invocation)
            .await
            .unwrap();
        let [attempt] = view.attempts.as_slice() else {
            panic!("expected one attempt")
        };
        let requests = provider.requests.lock().unwrap();
        if matches {
            let [sent] = requests.as_slice() else {
                panic!("expected one dispatch")
            };
            assert_eq!(sent.method, "resources/read");
            assert_eq!(sent.timeout_ms, 100);
            assert_eq!(
                sent.idempotency_key,
                Some(
                    call.invocation
                        .effect_key(&runtime.config.limits)
                        .unwrap()
                        .to_string()
                )
            );
            assert_eq!(attempt.replay_authorized, Some(true));
            assert_eq!(attempt.delivery, Some(McpDelivery::ResponseReceived));
        } else {
            assert!(requests.is_empty());
            assert_eq!(attempt.delivery, Some(McpDelivery::NotSent));
            assert_eq!(attempt.failure_code, Some(FailureCode::McpDescriptor));
        }
    }
}
