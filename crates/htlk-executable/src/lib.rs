#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

pub mod cbor;
pub mod digest;

mod document;
mod envelope;
mod expression;
mod graph;
mod identifier;
mod implementation;
mod json;
mod mcp;
mod metadata;
mod options;
mod policy;
pub mod record_accounting;
mod types;
mod uri_template;

pub use document::{CanonicalDocument, DocumentError, DocumentFields};
pub use envelope::{EXECUTABLE_FORMAT, EXECUTABLE_VERSION, EnvelopeError, ExecutableEnvelope};
pub use expression::{
    BinaryOperator, CoreFunction, Expression, ExpressionContext, ExpressionError, ExpressionKind,
    FunctionId, PathStep, PromptTemplate, ScalarLiteral, TemplatePart, ValueReference,
};
pub use graph::{
    Edge, EdgeDestination, EdgeSource, GraphRecordError, InspectionQuery, Node, NodeFields,
    Operation, PortTable, Scope, ScopeContext, ScopeFields,
};
pub use identifier::{Identifier, ParseIdentifierError};
pub use implementation::implementation_digest;
pub use json::{JsonDocument, JsonError, JsonPointer, JsonPointerError};
pub use mcp::policy::{
    AdoptedInference, CandidateSelection, DeclaredContractPolicy, ExtractionLimits,
    ExtractionPolicy, InferredSchemaPolicy, JSON_EXTRACTION_PROFILE, McpResultError,
    ToolResultPolicy,
};
pub use mcp::result::McpToolResult;
pub use metadata::{
    CORE_VERSION, EngineIdentity, ExecutionProfile, FunctionSignature, Library,
    MCP_PROTOCOL_VERSION, McpBinding, McpBindingKind, McpTransport, MetadataError, ServerIdentity,
};
pub use options::{ExecutionLimits, ExecutionOptionsError, RetryPolicy};
pub use policy::{EvaluatorLimits, PolicyDocument, PolicyError, PolicyFields};
pub use types::builtin_record_type;
pub use types::{BuiltinType, Port, TypeContext, TypeError, ValueType, ValueTypeKind};
pub use uri_template::variables as uri_template_variables;

#[test]
fn fragment_resolution_preserves_key_spelling_and_array_index_rules() {
    use cbor::{Limits, Value};
    let limits = Limits::default();
    let document = JsonDocument::new(br#"{"a/b":{"01":[null],"1":true}}"#, &limits).unwrap();
    let pointer = JsonPointer::from_fragment("#/a%7E1b/01/0", &limits).unwrap();
    assert_eq!(pointer.tokens(), ["a/b", "01", "0"]);
    assert_eq!(pointer.resolve(&document).unwrap(), &Value::Null);
    for (suffix, error) in [
        ("00", JsonPointerError::InvalidIndex { segment: 2 }),
        ("-", JsonPointerError::MissingTarget { segment: 2 }),
        ("1", JsonPointerError::MissingTarget { segment: 2 }),
        ("0/x", JsonPointerError::ScalarTraversal { segment: 3 }),
    ] {
        let pointer = JsonPointer::new(&format!("/a~1b/01/{suffix}"), &limits).unwrap();
        assert_eq!(pointer.resolve(&document), Err(error));
    }
}
