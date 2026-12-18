use super::*;

const USE: &str = r#"{"type":"tool_use","id":"a","name":"lookup","input":{"n":1}}"#;
const RESULT: &str = r#"{"type":"tool_result","toolUseId":"a","content":[]}"#;
const TEXT: &str = r#"{"type":"text","text":"ok"}"#;
const TOOL: &str = r#"{"name":"lookup","inputSchema":{"type":"object","required":["n"],"properties":{"n":{"type":"integer"}}}}"#;

fn sampling(messages: &str, extra: &str) -> JsonDocument {
    request(
        "sampling/createMessage",
        &format!(r#"{{"maxTokens":1,"messages":[{messages}]{extra}}}"#),
    )
}

#[test]
fn parallel_sampling_results_may_reorder_but_must_close_the_exact_preceding_set() {
    let limits = &Limits::default();
    let tools = config(&[Sampling, SamplingTools]).unwrap();
    let pair = |uses: &str, replies: &str| {
        format!(
            r#"{{"role":"assistant","content":[{uses}]}},{{"role":"user","content":[{replies}]}}"#
        )
    };
    let second = |s: &str| s.replace("\"a\"", "\"b\"");
    let uses = format!("{TEXT},{USE},{}", second(USE));
    let replies = format!("{},{RESULT}", second(RESULT));
    let valid = pair(&uses, &replies);
    let check = |history: &str| validate_client_request(&sampling(history, ""), &tools, limits);
    assert_eq!(check(&valid), Ok(McpIncomingKind::Sampling));
    let combined = sampling(&valid, r#","includeContext":"thisServer""#);
    let both = config(&[
        Sampling,
        SamplingTools,
        SamplingContext,
        SamplingToolsContext,
    ])
    .unwrap();
    assert_eq!(
        validate_client_request(&combined, &both, limits),
        Ok(McpIncomingKind::Sampling)
    );
    for service in [SamplingTools, SamplingContext] {
        let partial = config(&[Sampling, service]).unwrap();
        assert_eq!(
            validate_client_request(&combined, &partial, limits),
            Err(InvalidRequest)
        );
    }
    for history in [
        format!(r#"{{"role":"user","content":{RESULT}}}"#),
        format!(
            r#"{},{{"role":"user","content":{RESULT}}}"#,
            pair(USE, TEXT)
        ),
        format!(
            r#"{},{{"role":"user","content":{}}}"#,
            pair(&uses, RESULT),
            second(RESULT)
        ),
        pair(&uses, RESULT),
        pair(&uses, &format!("{RESULT},{RESULT}")),
        pair(&uses, &format!("{replies},{TEXT}")),
        pair(USE, &second(RESULT)),
        format!("{valid},{}", pair(USE, RESULT)),
        valid.replace("assistant", "user"),
        valid.replace("user", "assistant"),
        format!(r#"{{"role":"assistant","content":{USE}}}"#),
    ] {
        assert_eq!(check(&history), Err(InvalidRequest), "{history}");
    }
}

#[test]
fn sampling_choice_binds_host_uses_to_unique_declarations_and_checked_inputs() {
    let limits = &Limits::default();
    let tools = config(&[Sampling, SamplingTools]).unwrap();
    let declare = |mode: &str, list: &str| {
        sampling(
            "",
            &format!(r#","tools":[{list}],"toolChoice":{{"mode":"{mode}"}}"#),
        )
    };
    let duplicate = declare("auto", &format!("{TOOL},{TOOL}"));
    assert_eq!(
        validate_client_request(&duplicate, &tools, limits),
        Err(InvalidRequest)
    );
    let required = declare("required", TOOL);
    let none = declare("none", TOOL);
    let answer = |request: &JsonDocument, role: &str, content: &str| {
        let result = doc(&format!(
            r#"{{"role":"{role}","model":"m","content":[{content}]}}"#
        ));
        validate_client_result(request, &result, &tools, limits)
    };
    answer(&required, "assistant", USE).unwrap();
    answer(&none, "assistant", TEXT).unwrap();
    assert_eq!(answer(&none, "assistant", USE), Err(InvalidResponse));
    assert_eq!(answer(&required, "user", USE), Err(InvalidResponse));
    for content in [
        TEXT.into(),
        RESULT.into(),
        format!("{USE},{USE}"),
        USE.replace("lookup", "other"),
        USE.replace(":1", ":true"),
    ] {
        assert_eq!(
            answer(&required, "assistant", &content),
            Err(InvalidResponse),
            "{content}"
        );
    }
}
