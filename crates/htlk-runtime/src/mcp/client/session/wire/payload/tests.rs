use super::*;

#[test]
fn selected_member_retains_lexical_evidence_across_escaped_keys_and_nested_decoys() {
    let limits = Limits::default();
    for value in [
        r#"[ {"k":"} ] \""} , 0 ]"#,
        r#"{"π":"[{}]","empty":"","nested":[["雪\\",{"}":"]"}]]}"#,
        r#""a\\b\"c""#,
        "1.00e+2",
        "false",
        "null",
    ] {
        let text = format!(
            " \r\n{{ \"nested\": [{{\"result\":false}}] ,\t\"re\\u0073ult\" \n: {value} \t, \"tail\":1 }}"
        );
        let admitted = JsonDocument::new(text.as_bytes(), &limits).unwrap();
        let raw = member(text.as_bytes(), "result", &limits).unwrap();
        assert_eq!(raw, value.as_bytes());
        let Value::Map(fields) = admitted.value() else {
            panic!()
        };
        assert_eq!(
            fields.get("result"),
            Some(JsonDocument::new(raw, &limits).unwrap().value())
        );
    }
}

#[test]
fn absent_or_incomplete_spans_do_not_produce_partial_evidence() {
    for text in [
        "[]",
        "{}",
        r#"{"nested":{"result":1}}"#,
        r#"{result:1}"#,
        r#"{"result" 1}"#,
        r#"{"result":}"#,
        r#"{"result":"unfinished"#,
        r#"{"result":[{"partial":true}"#,
        r#"{"result":{"key":"}]"#,
        r#"{"result":"#,
        r#"{"\q":1}"#,
    ] {
        assert_eq!(
            member(text.as_bytes(), "result", &Limits::default())
                .unwrap_err()
                .code(),
            FailureCode::McpProtocol
        );
    }
}
