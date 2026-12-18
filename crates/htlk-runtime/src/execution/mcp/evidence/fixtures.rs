use super::*;
use htlk_executable::{McpTransport, ServerIdentity};

pub(in crate::execution) fn tool(limits: &Limits) -> McpBinding {
    with_policy(limits, Default::default())
}

pub(super) fn with_policy(
    limits: &Limits,
    policy: htlk_executable::ToolResultPolicy,
) -> McpBinding {
    let server = ServerIdentity::new(
        "test".into(),
        McpTransport::Stdio,
        "peer".into(),
        "1".into(),
        limits,
    )
    .unwrap();
    McpBinding::new(
        server,
        hash_bytes(br#"{"name":"tool","inputSchema":{"type":"object"}}"#),
        McpBindingKind::Tool {
            name: "tool".into(),
            input_schema: hash_bytes(br#"{"type":"object"}"#),
            output_schema: None,
            result_policy: Box::new(policy),
        },
        limits,
    )
    .unwrap()
}
