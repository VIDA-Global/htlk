use super::*;

fn validate(raw: &str, limits: &Limits) -> Result<EvaluationUsage, Error> {
    validate_typed_value(
        document(raw).value(),
        &T::builtin(P::McpToolResult),
        None,
        limits,
        &POLICY,
    )
}

#[test]
fn ambiguous_tool_output_requires_distinct_candidates_real_spans_and_typed_assessments() {
    let schema = crate::digest::hash_bytes(b"schema");
    let raw = r#"{
        "protocol_result":{"content":[{"type":"text","text":"π null 42"}]},
        "extraction":{"status":"ambiguous","candidates":[
            {"id":"candidate_0","validation":"parsed","value":null,"sources":[
                {"origin":"text","method":"embedded","content_block_index":0,"byte_start":3,"byte_end":7}]},
            {"id":"candidate_1","validation":"parsed","value":42,"sources":[
                {"origin":"text","method":"embedded","content_block_index":0,"byte_start":8,"byte_end":10}]}
        ]},
        "validation":{
            "declared_schema":{"status":"invalid","schema":"HASH","mode":"report"},
            "inferred_schema":{"status":"missing","schema":"HASH","mode":"observe"},
            "application_schema":{"status":"not_configured"}
        }
    }"#.replace("HASH", &schema.to_string());
    let limits = &Limits::default();
    validate(&raw, limits).unwrap();
    let malformed = raw.replace(r#""content":"#, r#""isError":1,"content":"#);
    // The original text and its spans still justify both extracted candidates.
    htlk_executable::McpToolResult::from_value(document(&malformed).value(), limits).unwrap();
    assert_eq!(
        validate(&malformed, limits).unwrap_err(),
        Error::OperandType
    );
    for (original, forged) in [
        (r#""extraction":"#, r#""data":null,"extraction":"#),
        (
            r#""candidates":"#,
            r#""selected_candidate_id":"candidate_1","candidates":"#,
        ),
        (r#""byte_start":3"#, r#""byte_start":1"#),
        (r#""value":42"#, r#""value":43"#),
        (r#""observe""#, r#""report""#),
        (r#","mode":"report""#, ""),
        (r#""type":"text""#, r#""type":"unknown""#),
    ] {
        let changed = raw.replacen(original, forged, 1);
        assert_ne!(changed, raw);
        assert_eq!(
            validate(&changed, limits).unwrap_err(),
            Error::OperandType,
            "{original}"
        );
    }
}

#[test]
fn overlapping_valid_json_spans_share_one_source_validation_allowance() {
    let limits = Limits {
        max_document_bytes: 8192,
        ..Default::default()
    };
    let text = format!("{}null{}", " ".repeat(2048), " ".repeat(2052));
    let envelope = |extra: usize| {
        let sources = (0..8).map(|start| {
            let end = start + 4096 + if start == 7 { extra } else { 0 };
            format!(r#"{{"origin":"text","method":"embedded","content_block_index":0,"byte_start":{start},"byte_end":{end}}}"#)
        }).collect::<Vec<_>>().join(",");
        format!(
            r#"{{
            "protocol_result":{{"content":[{{"type":"text","text":"{text}"}}]}},
            "extraction":{{"status":"selected","selected_candidate_id":"candidate_0","candidates":[
                {{"id":"candidate_0","validation":"parsed","value":null,"sources":[{sources}]}}
            ]}},
            "data":null,
            "validation":{{
                "declared_schema":{{"status":"not_configured"}},
                "inferred_schema":{{"status":"not_configured"}},
                "application_schema":{{"status":"not_configured"}}
            }}
        }}"#
        )
    };
    validate(&envelope(0), &limits).unwrap();
    assert_eq!(
        validate(&envelope(1), &limits).unwrap_err(),
        Error::Limit("source validation work")
    );
}
