use super::*;
mod fragments;

fn extract(raw: &str, policy: &ExtractionPolicy) -> ExtractionReport {
    let limits = Limits::default();
    let document = JsonDocument::new(raw.as_bytes(), &limits).unwrap();
    extract_mcp_json(&document, policy, None, &limits).unwrap()
}

fn exhausted(report: &ExtractionReport, limit: &str) {
    assert_eq!(report.status(), ExtractionStatus::Exhausted);
    assert_eq!(report.exhausted_limit(), Some(limit));
    assert_eq!(report.data(), None);
    assert_eq!(report.selected_index(), None);
}

#[test]
fn distinct_text_candidates_can_exceed_the_former_limit_without_relaxing_explicit_policy() {
    let blocks = (0..65)
        .map(|n| format!(r#"{{"type":"text","text":"[{n}]"}}"#))
        .collect::<Vec<_>>()
        .join(",");
    let raw = format!(r#"{{"content":[{blocks}]}}"#);
    let mut policy = ExtractionPolicy::default();
    let report = extract(&raw, &policy);
    assert_eq!(report.candidates().len(), 65);
    assert_eq!(report.exhausted_limit(), None);
    policy.limits.candidates = 64;
    exhausted(&extract(&raw, &policy), "candidates");
}

#[test]
fn structured_preflight_stops_before_text_or_candidate_publication() {
    let raw = r#"{"structuredContent":{"k":"wide"},"content":[{"type":"text","text":"true"}]}"#;
    for bound in [1, 2, 3, 6] {
        let mut policy = ExtractionPolicy::default();
        policy.limits.work = bound;
        let report = extract(raw, &policy);
        exhausted(&report, "work");
        assert!(report.candidates().is_empty());
        assert_eq!(report.usage().inspected_bytes, 0);
    }
    for bound in [127, 128, 271, 272, 399, 400, 463] {
        let mut policy = ExtractionPolicy::default();
        policy.limits.allocation_bytes = bound;
        let report = extract(raw, &policy);
        exhausted(&report, "allocation_bytes");
        assert!(report.usage().allocation_bytes <= bound);
        assert_eq!(report.usage().parsed_bytes, 0);
    }
    let mut policy = ExtractionPolicy::default();
    policy.limits.depth = 1;
    let report = extract(r#"{"structuredContent":{"k":[0]},"content":[]}"#, &policy);
    exhausted(&report, "depth");
}

#[test]
fn equal_documents_pay_for_two_parses_one_value_and_both_original_spans() {
    let raw = r#"{"content":[{"type":"text","text":"{}"},{"type":"text","text":"{}"}]}"#;
    let mut policy = ExtractionPolicy::default();
    policy.limits.allocation_bytes = 2 * (64 * 2 + 256) + (64 * 2 + 1024) + 512;
    policy.limits.output_bytes = 512 + (8 * 2 + 512) + 256;
    policy.limits.parsed_bytes = 4;
    policy.limits.inspected_bytes = 4;
    policy.limits.candidates = 1;
    let report = extract(raw, &policy);
    assert_eq!(report.status(), ExtractionStatus::Selected);
    assert_eq!(
        report.usage().allocation_bytes,
        policy.limits.allocation_bytes
    );
    assert_eq!(report.usage().output_bytes, policy.limits.output_bytes);
    let source = |block| ExtractionSource::Text {
        block,
        start: 0,
        end: 2,
        method: TextExtractionMethod::WholeBlock,
    };
    assert_eq!(report.candidates()[0].sources(), [source(0), source(1)]);
    for limit in ["allocation_bytes", "output_bytes", "work"] {
        let mut tight = policy.clone();
        match limit {
            "allocation_bytes" => tight.limits.allocation_bytes -= 1,
            "output_bytes" => tight.limits.output_bytes -= 1,
            _ => tight.limits.work = 26,
        }
        let partial = extract(raw, &tight);
        exhausted(&partial, limit);
        assert_eq!(partial.candidates()[0].sources(), [source(0)]);
    }
}

#[test]
fn a_claimed_fence_partitions_embedded_scans_without_changing_utf8_byte_offsets() {
    use TextExtractionMethod::{Embedded, Fence};
    let raw = r#"{"content":[{"type":"text","text":"π {}\n```json\n \t{} \r\n```\né {}"}]}"#;
    let report = extract(raw, &ExtractionPolicy::default());
    assert_eq!(report.status(), ExtractionStatus::Selected);
    let source = |start, method| ExtractionSource::Text {
        block: 0,
        start,
        end: start + 2,
        method,
    };
    assert_eq!(report.candidates().len(), 1);
    assert_eq!(
        report.candidates()[0].sources(),
        [source(16, Fence), source(3, Embedded), source(28, Embedded)]
    );
}

#[test]
fn embedded_span_storage_and_sorting_are_charged_before_reparsing() {
    let raw = r#"{"content":[{"type":"text","text":"x{}"}]}"#;
    let mut policy = ExtractionPolicy::default();
    policy.limits.allocation_bytes = 64 * 3 + 256 + 256 + 32;
    let report = extract(raw, &policy);
    exhausted(&report, "allocation_bytes");
    assert_eq!(report.usage().parsed_bytes, 3);
    assert_eq!(
        report.usage().allocation_bytes,
        policy.limits.allocation_bytes
    );
    policy = ExtractionPolicy::default();
    policy.limits.work = 3 * (1 + 4 + 6 + 1) + 1;
    let report = extract(raw, &policy);
    exhausted(&report, "work");
    assert_eq!(report.usage().work, 36);
    assert_eq!(report.usage().parsed_bytes, 3);
    let report = extract(
        r#"{"content":[{"type":"text","text":"``json\ntrue\n``"}]}"#,
        &ExtractionPolicy::default(),
    );
    assert_eq!(report.status(), ExtractionStatus::None);
}
