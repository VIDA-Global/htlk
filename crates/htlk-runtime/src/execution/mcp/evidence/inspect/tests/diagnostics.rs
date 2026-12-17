use super::*;
use crate::execution::mcp::evidence::fixtures::with_policy;

async fn recorded(raw: &[u8], budgets: &[usize]) -> Vec<Value> {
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
    budgets
        .iter()
        .map(|&budget| {
            let mut policy = htlk_executable::ToolResultPolicy::default();
            policy.extraction.limits.diagnostic_bytes = budget;
            let binding = with_policy(limits, policy);
            let result = assess(&runtime, &executable, &binding, raw).unwrap();
            let observation = Observation {
                identity: (invocation, attempt),
                binding: &binding,
                raw_digest: hash_bytes(raw),
                delivery: McpDelivery::ResponseReceived,
            };
            let record = observation
                .record_value(Ok(&result), &SecurityLabels::default(), limits)
                .unwrap();
            field(&record, "normalization").unwrap().clone()
        })
        .collect()
}

#[actix::test]
async fn parse_diagnostics_are_a_redacted_ordered_prefix_with_an_exact_truncation_flag() {
    let raw = br#"{"content":[{"type":"text","text":"secret"},{"type":"text","text":"bad"}]}"#;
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
    let records = recorded(raw, &[256, 257, 512, 513]).await;
    assert_eq!(records.len(), 4);
    for (saved, count) in records.iter().zip([0, 1, 1, 2]) {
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

#[actix::test]
async fn deduplicated_candidate_keeps_total_provenance_even_when_source_details_are_truncated() {
    let raw = br#"{"content":[{"type":"text","text":"{}"},{"type":"text","text":"{}"}]}"#;
    let expected = [0, 1].map(|block| {
        object([
            ("origin", Value::Text("text".into())),
            ("method", Value::Text("whole_block".into())),
            ("content_block_index", Value::Integer(block)),
            ("byte_start", Value::Integer(0)),
            ("byte_end", Value::Integer(2)),
        ])
        .unwrap()
    });
    let first = 1 + 512 + 256;
    let second = first
        + cbor::encode(&expected[0], &Limits::default())
            .unwrap()
            .len()
        + 9;
    let records = recorded(raw, &[first - 1, first, second - 1, second]).await;
    assert_eq!(records.len(), 4);
    for (saved, count) in records.iter().zip([0, 1, 1, 2]) {
        assert_eq!(field(saved, "candidate_count").unwrap(), &Value::Integer(1));
        let Value::Array(detail) = field(saved, "detail").unwrap() else {
            panic!()
        };
        let [candidate] = detail.as_slice() else {
            panic!()
        };
        assert_eq!(
            field(candidate, "source_count").unwrap(),
            &Value::Integer(2)
        );
        assert_eq!(
            field(candidate, "sources").unwrap(),
            &Value::Array(expected[..count].to_vec())
        );
        assert_eq!(
            field(saved, "detail_truncated").unwrap(),
            &Value::Bool(count < 2)
        );
    }
}
