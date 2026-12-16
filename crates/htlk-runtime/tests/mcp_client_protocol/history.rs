use super::*;
use McpClientService::{Sampling, SamplingTools};

const USE: &str = r#"{"type":"tool_use","id":"one","name":"weather","input":{"city":"Rome"}}"#;
const RESULT: &str = r#"{"type":"tool_result","toolUseId":"one","content":[]}"#;

fn message(role: &str, blocks: &str) -> String {
    format!(r#"{{"role":"{role}","content":[{blocks}]}}"#)
}

#[test]
fn history_alone_requires_tool_support_and_complete_adjacent_pairs() {
    let tools = config(&[Sampling, SamplingTools]);
    let plain = config(&[Sampling]);
    let limits = Limits::default();
    let assistant = message("assistant", USE);
    let user = message("user", RESULT);
    let pair = format!("{assistant},{user}");
    let incoming = |history: &str| {
        request(
            "sampling/createMessage",
            &format!(r#"{{"maxTokens":10,"messages":[{history}]}}"#),
        )
    };
    validate_client_request(&incoming(&pair), &tools, &limits).unwrap();
    assert!(validate_client_request(&incoming(&pair), &plain, &limits).is_err());
    let second = USE.replace("\"one\"", "\"two\"");
    for invalid in [
        user.clone(),
        assistant.clone(),
        format!("{pair},{pair}"),
        format!("{assistant},{}", message("assistant", RESULT)),
        format!(
            "{},{}",
            message("assistant", &format!("{USE},{second}")),
            user
        ),
        format!(
            "{assistant},{}",
            message("user", r#"{"type":"text","text":"interrupted"}"#)
        ),
    ] {
        assert!(
            validate_client_request(&incoming(&invalid), &tools, &limits).is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn tool_results_need_one_assistant_use_per_identity_and_resolvable_output_schemas() {
    let limits = Limits::default();
    let tools = config(&[Sampling, SamplingTools]);
    let declare = |schema: &str| {
        request(
            "sampling/createMessage",
            &format!(
                r#"{{"messages":[],"maxTokens":10,"tools":[{{"name":"weather","inputSchema":{{"type":"object"}},"outputSchema":{schema}}}]}}"#
            ),
        )
    };
    let input = declare(r#"{"type":"object"}"#);
    validate_client_request(&input, &tools, &limits).unwrap();
    let unresolved = declare(r#"{"type":"object","$ref":"https://example.invalid/missing"}"#);
    assert!(validate_client_request(&unresolved, &tools, &limits).is_err());
    let result = |role: &str, content: &str| {
        doc(&format!(
            r#"{{"role":"{role}","model":"actual","content":[{content}],"stopReason":"toolUse"}}"#
        ))
    };
    validate_client_result(&input, &result("assistant", USE), &tools, &limits).unwrap();
    for invalid in [
        result("user", USE),
        result("assistant", &format!("{USE},{USE}")),
    ] {
        assert!(validate_client_result(&input, &invalid, &tools, &limits).is_err());
    }
    let basic = request(
        "sampling/createMessage",
        r#"{"messages":[],"maxTokens":10}"#,
    );
    assert!(
        validate_client_result(
            &basic,
            &result("assistant", USE),
            &config(&[Sampling]),
            &limits
        )
        .is_err()
    );
}
