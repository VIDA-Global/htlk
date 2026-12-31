#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

use htlk_analyzer::*;
use htlk_executable::*;

pub mod artifact;
pub mod binding;
pub mod clock;
mod evaluate;
pub mod execution;
pub mod failure;
pub mod identity;
pub mod influence;
pub mod inspection;
pub mod mcp;
mod native;
pub mod records;
pub mod retention;
mod run;
mod runtime;
mod runtime_type;
pub mod source;
pub mod stdlib;
pub use stdlib::{StandardLibrary, StandardLibraryCatalog, StandardLibrarySelection};
pub mod store;
mod uri_template;
mod verified;

pub use evaluate::checked::{CallbackArgument, CallbackInvocation, CheckedExpression};
pub use evaluate::{
    ConditionResult, ConditionValue, EvaluationArgument, EvaluationContext, EvaluationError,
    EvaluationFrame, EvaluationMeter, EvaluationOutcome, EvaluationResult, EvaluationUsage,
    EvaluationValue, evaluate, evaluate_condition,
};
pub use inspection::{InspectionContext, InspectionError, InspectionPolicy, Inspector};
pub use mcp::content::{link_mcp_content_library, mcp_content_library};
pub use mcp::extract::{
    ExtractedCandidate, ExtractionDiagnostic, ExtractionError, ExtractionReport, ExtractionSource,
    ExtractionStatus, ExtractionUsage, TextExtractionMethod, extract_mcp_json,
};
pub use mcp::normalize::{
    NormalizedToolResult, ToolNormalizationError, ToolResultFailure, normalize_mcp_tool_result,
};
pub use mcp::protocol::{
    validate_mcp_prompt_result, validate_mcp_tool_result, validate_resource_snapshot,
};
pub use native::{
    NativeCallContext, NativeFunction, NativeFunctionImpl, NativeRegistry, NativeRegistryError,
    native_profile,
};
pub use run::{RunStartRequest, RunStarted};
pub use runtime::{
    Attestation, Authorization, GraphRegistration, HostContext, Runtime, RuntimeConfig,
    RuntimeError, RuntimeOptions, RuntimePolicy, RuntimeTuning,
};
pub use runtime_type::schema::SchemaProjection;
pub use runtime_type::{project_typed_value, validate_typed_value};
pub use uri_template::expand_uri_template;
pub use verified::{
    ExecutableVerificationError, VerifiedExecutable, verify_executable, verify_executable_owned,
};

#[test]
fn uri_expansion_uses_exact_argument_names_and_operator_specific_escaping() {
    let limits = cbor::Limits::default();
    let arguments = JsonDocument::new(br#"{"x":"a/b ?","y":"+"}"#, &limits).unwrap();
    let uri = expand_uri_template("urn:{+x}{?y,x}", arguments.value(), &limits).unwrap();
    assert_eq!(uri, "urn:a/b%20??y=%2B&x=a%2Fb%20%3F");
    for input in [
        r#"{"x":"a"}"#,
        r#"{"x":"a","Y":"b"}"#,
        r#"{"x":"a","y":1}"#,
        r#"{"x":"a","y":"b","z":""}"#,
    ] {
        let other = JsonDocument::new(input.as_bytes(), &limits).unwrap();
        assert!(matches!(
            expand_uri_template("urn:{+x}{?y,x}", other.value(), &limits),
            Err(LinkageError::McpInterfaceMismatch)
        ));
    }
}
