use super::*;
use McpToolTaskMode::{Inline, Task};

fn json(raw: &str) -> JsonDocument {
    JsonDocument::new(raw.as_bytes(), &Limits::default()).unwrap()
}

fn descriptor(support: &str) -> JsonDocument {
    json(&format!(
        r#"{{"name":"read","inputSchema":{{"type":"object"}},"execution":{{"taskSupport":"{support}"}}}}"#
    ))
}

#[actix::test]
async fn tool_preparation_enforces_the_selected_mode_and_preserves_argument_and_progress_identity()
{
    let (client, session) = peer(None).await;
    let params = json(r#"{"name":"read","arguments":{"key":"π"},"_meta":{"progressToken":0}}"#);
    let task = Task { ttl_ms: Some(17) };
    let augmented = json(
        r#"{"name":"read","arguments":{"key":"π"},"_meta":{"progressToken":0},"task":{"ttl":17}}"#,
    );
    for (support, mode) in [
        ("required", task),
        ("optional", task),
        ("optional", Inline),
        ("forbidden", Inline),
    ] {
        let tool = descriptor(support);
        let prepared = session
            .prepare_tool_task_call(&tool, params.clone(), mode)
            .unwrap();
        assert_eq!(prepared.descriptor(), &tool);
        assert_eq!(prepared.mode(), mode);
        assert_eq!(
            prepared.params().value(),
            if mode == Inline {
                params.value()
            } else {
                augmented.value()
            }
        );
    }
    for (support, mode) in [("required", Inline), ("forbidden", task)] {
        assert!(matches!(
            session.prepare_tool_task_call(&descriptor(support), params.clone(), mode),
            Err(McpTaskError::Unsupported)
        ));
    }
    for invalid in [
        r#"{"name":"other"}"#,
        r#"{"name":"read","task":{}}"#,
        r#"{"name":"read","arguments":[]}"#,
        r#"{"name":"read","_meta":false}"#,
        r#"{"name":"read","_meta":{"progressToken":true}}"#,
    ] {
        assert!(matches!(
            session.prepare_tool_task_call(&descriptor("optional"), json(invalid), task),
            Err(McpTaskError::InvalidInput)
        ));
    }
    session.close().await.unwrap();
    client.shutdown().await.unwrap();
}
