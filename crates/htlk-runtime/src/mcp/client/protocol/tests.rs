use super::*;
use McpClientService::*;
use McpClientValidationError::*;
mod history;

struct NoDispatch;

impl McpClientHandler for NoDispatch {
    fn handle<'a>(
        &'a self,
        _: &'a McpInteractionContext,
        _: &'a JsonDocument,
    ) -> McpServiceFuture<'a> {
        panic!("protocol admission must not invoke the handler")
    }
}

fn config(services: &[McpClientService]) -> Result<McpClientConfig, RuntimeFailure> {
    let handler: Arc<dyn McpClientHandler> = Arc::new(NoDispatch);
    McpClientConfig::new(
        Default::default(),
        services.iter().map(|s| (*s, handler.clone())).collect(),
        None,
    )
}

fn doc(json: &str) -> JsonDocument {
    JsonDocument::new(json.as_bytes(), &Limits::default()).unwrap()
}

fn request(method: &str, params: &str) -> JsonDocument {
    doc(&format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{params}}}"#
    ))
}

#[test]
fn roots_require_parseable_file_urls_and_failures_map_to_redacted_rpc_codes() {
    let limits = &Limits::default();
    let list = request("roots/list", "{}");
    let installed = config(&[Roots]).unwrap();
    let check = |uri: &str| {
        let result = doc(&format!(
            r#"{{"roots":[{{"uri":"file:///first"}},{{"uri":"{uri}"}}]}}"#
        ));
        validate_client_result(&list, &result, &installed, limits)
    };
    check("file:///private%20folder").unwrap();
    for uri in [
        "https://private.invalid/",
        "file://[invalid/private",
        "file:/private",
    ] {
        assert_eq!(check(uri), Err(InvalidResponse));
    }
    let unknown = request("private/method", "{}");
    let malformed = request("roots/list", "false");
    for (error, code, detail) in [
        (
            validate_client_request(&unknown, &installed, limits).unwrap_err(),
            -32601,
            "Unsupported",
        ),
        (
            validate_client_request(&malformed, &installed, limits).unwrap_err(),
            -32602,
            "parameters",
        ),
        (check("file://[private").unwrap_err(), -32603, "result"),
    ] {
        assert_eq!(error.rpc_code(), code);
        let message = error.to_string();
        assert!(message.contains(detail) && !message.contains("private"));
    }
}

#[test]
fn elicitation_requires_the_exact_installed_mode_before_accepting_content() {
    let limits = &Limits::default();
    let form = config(&[ElicitationForm]).unwrap();
    let url = config(&[ElicitationUrl]).unwrap();
    let method = "elicitation/create";
    let ask = request(
        method,
        r#"{"mode":"form","message":"Choose","requestedSchema":{"type":"object","properties":{}}}"#,
    );
    let visit = request(
        method,
        r#"{"mode":"url","message":"Visit","elicitationId":"visit","url":"https://example.invalid/"}"#,
    );
    assert_eq!(
        validate_client_request(&ask, &form, limits),
        Ok(McpIncomingKind::Form)
    );
    assert_eq!(
        validate_client_request(&visit, &url, limits),
        Ok(McpIncomingKind::Url)
    );
    for (input, config) in [
        (&visit, &form),
        (&ask, &url),
        (&request(method, r#"{"mode":"unknown"}"#), &url),
    ] {
        assert_eq!(
            validate_client_request(input, config, limits),
            Err(InvalidRequest)
        );
    }
    for input in [&ask, &visit, &request("roots/list", "{}")] {
        assert_eq!(
            validate_client_request(input, &config(&[]).unwrap(), limits),
            Err(UnsupportedMethod)
        );
    }
    for content in [
        r#"{"values":[1]}"#,
        r#"{"values":["a",false]}"#,
        r#"{"nested":{}}"#,
        r#"{"missing":null}"#,
    ] {
        let result = doc(&format!(r#"{{"action":"accept","content":{content}}}"#));
        assert_eq!(
            validate_client_result(&ask, &result, &form, limits),
            Err(InvalidResponse)
        );
    }
    let selected = doc(r#"{"action":"accept","content":{"values":["a","b"]}}"#);
    validate_client_result(&ask, &selected, &form, limits).unwrap();
    assert_eq!(
        validate_client_result(&visit, &selected, &url, limits),
        Err(InvalidResponse)
    );
    assert_eq!(
        validate_client_result(
            &visit,
            &doc(r#"{"action":"accept","_meta":false}"#),
            &url,
            limits
        ),
        Err(InvalidResponse)
    );
}

#[test]
fn sampling_requires_every_requested_extension_and_the_combined_handler() {
    for invalid in [
        &[SamplingTools][..],
        &[SamplingContext],
        &[Sampling, SamplingToolsContext],
        &[Sampling, SamplingTools, SamplingContext],
    ] {
        assert_eq!(config(invalid).err().unwrap().code(), FailureCode::Profile);
    }
    let all = config(&[
        Sampling,
        SamplingTools,
        SamplingContext,
        SamplingToolsContext,
    ])
    .unwrap();
    let basic = config(&[Sampling]).unwrap();
    let tools = config(&[Sampling, SamplingTools]).unwrap();
    let context = config(&[Sampling, SamplingContext]).unwrap();
    for (extra, service) in [
        (r#""includeContext":"none""#, Sampling),
        (r#""includeContext":"thisServer""#, SamplingContext),
        (r#""tools":[]"#, SamplingTools),
        (r#""toolChoice":{"mode":"auto"}"#, SamplingTools),
        (
            r#""tools":[],"includeContext":"allServers""#,
            SamplingToolsContext,
        ),
    ] {
        let params = format!(
            r#"{{"messages":[{{"role":"user","content":{{"type":"text","text":"hello"}}}}],"maxTokens":10,{extra}}}"#
        );
        let input = request("sampling/createMessage", &params);
        assert_eq!(
            sampling_service(as_map(doc(&params).value()).unwrap()),
            service
        );
        for (config, allowed) in [
            (&all, true),
            (&basic, service == Sampling),
            (&tools, matches!(service, Sampling | SamplingTools)),
            (&context, matches!(service, Sampling | SamplingContext)),
        ] {
            let expected = if allowed {
                Ok(McpIncomingKind::Sampling)
            } else {
                Err(InvalidRequest)
            };
            assert_eq!(
                validate_client_request(&input, config, &Limits::default()),
                expected,
                "{extra}"
            );
        }
    }
}
