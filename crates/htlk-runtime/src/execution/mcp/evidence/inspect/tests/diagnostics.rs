use super::*;
use crate::execution::mcp::evidence::fixtures::with_policy;

#[actix::test]
async fn parse_diagnostics_are_a_redacted_ordered_prefix_with_an_exact_truncation_flag() {
    let raw = br#"{"content":[{"type":"text","text":"secret"},{"type":"text","text":"bad"}]}"#;
    let (runtime, context, lease, _) = step::tests::waiting_run().await;
    let limits = &runtime.config.limits;
    let node = control::all(&runtime, &lease, RecordFamily::Invocation)
        .await
        .unwrap()
        .remove(0);
    let invocation = node.key.id.parse().unwrap();
    let attempt = AttemptId::new(invocation, 1, limits).unwrap();
    let view = runtime
        .inspect_node(&context, lease.run_id(), invocation)
        .await
        .unwrap();
    let executable = runtime.admitted(view.origin_executable).await.unwrap();
    let expected = [(0, 0, 6), (1, 0, 3)].map(|(index, start, end)| {
        object([
            ("kind", Value::Text("parse".into())),
            ("category", Value::Text("invalid_json".into())),
            ("content_block_index", Value::Integer(index)),
            ("byte_start", Value::Integer(start)),
            ("byte_end", Value::Integer(end)),
        ])
        .unwrap()
    });
    for (budget, count) in [(256, 0), (257, 1), (512, 1), (513, 2)] {
        let mut policy = htlk_executable::ToolResultPolicy::default();
        policy.extraction.limits.diagnostic_bytes = budget;
        let binding = with_policy(limits, policy);
        let result = assess(&runtime, &executable, &binding, raw).unwrap();
        assert_eq!(result.extraction().diagnostics().len(), 2);
        let observation = Observation {
            identity: (invocation, attempt),
            binding: &binding,
            raw_digest: hash_bytes(raw),
            delivery: McpDelivery::ResponseReceived,
        };
        let record = observation
            .record_value(Ok(&result), &SecurityLabels::default(), limits)
            .unwrap();
        let saved = field(&record, "normalization").unwrap();
        assert_eq!(
            field(saved, "detail").unwrap(),
            &Value::Array(expected[..count].to_vec())
        );
        assert_eq!(
            field(saved, "detail_truncated").unwrap(),
            &Value::Bool(count < 2)
        );
    }
}
