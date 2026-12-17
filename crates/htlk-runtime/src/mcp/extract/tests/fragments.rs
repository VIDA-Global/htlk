use super::*;

fn inspect(text: &str) -> ExtractionReport {
    let encoded = JsonDocument::from_value(&Value::Text(text.into()), &Limits::default()).unwrap();
    let text = std::str::from_utf8(encoded.as_bytes()).unwrap();
    let raw = format!(r#"{{"content":[{{"type":"text","text":{text}}}]}}"#);
    extract(&raw, &ExtractionPolicy::default())
}

#[test]
fn scalar_evidence_needs_a_complete_matching_fence_of_sufficient_width() {
    for (open, close) in [("```", "```"), ("~~~JsOn", "~~~~"), ("```` json", "````")] {
        let text = format!("π\n  {open}\r\n\tfalse \r\n {close}\n");
        let report = inspect(&text);
        assert_eq!(report.data(), Some(&Value::Bool(false)));
        let start = text.find("false").unwrap();
        assert_eq!(
            report.candidates()[0].sources(),
            [ExtractionSource::Text {
                block: 0,
                start,
                end: start + 5,
                method: TextExtractionMethod::Fence,
            }]
        );
    }
    for (open, close) in [
        ("~~", "~~"),
        ("~~~", "```"),
        ("````", "```"),
        ("~~~", "~~~x"),
        ("```toml", "```"),
        ("```json", ""),
    ] {
        let report = inspect(&format!("{open}\nfalse\n{close}"));
        assert_eq!(report.status(), ExtractionStatus::None, "{open} {close}");
    }
}

#[test]
fn escaped_quotes_hide_decoys_and_adjacent_containers_keep_distinct_spans() {
    let prefix = r#"π "not \"{}\" or [1]" "#;
    let first = r#"{"a":[{"x":"}\"["}]}"#;
    let second = r#"["\\"]"#;
    let report = inspect(&format!("{prefix}{first}{second}"));
    assert_eq!(report.status(), ExtractionStatus::Ambiguous);
    assert_eq!(report.candidates().len(), 2);
    let mut start = prefix.len();
    for (candidate, raw) in report.candidates().iter().zip([first, second]) {
        assert_eq!(candidate.document().as_bytes(), raw.as_bytes());
        assert_eq!(
            candidate.sources(),
            [ExtractionSource::Text {
                block: 0,
                start,
                end: start + raw.len(),
                method: TextExtractionMethod::Embedded,
            }]
        );
        start += raw.len();
    }
}
