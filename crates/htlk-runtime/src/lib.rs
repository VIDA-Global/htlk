#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

use htlk_analyzer::*;
use htlk_executable::*;

pub mod artifact;
pub mod binding;
mod checked_evaluate;
pub mod clock;
mod evaluate;
pub mod execution;
pub mod failure;
pub mod identity;
pub mod influence;
pub mod inspection;
pub mod mcp;
mod mcp_content;
mod mcp_control;
mod mcp_extract;
mod mcp_normalize;
mod mcp_protocol;
mod native_profile;
mod native_registry;
pub mod records;
pub mod retention;
mod run;
mod runtime;
mod runtime_type;
mod schema_projection;
pub mod source;
mod sqlite_worker;
#[cfg(all(test, feature = "sqlite"))]
mod sqlite_worker_tests;
pub mod store;
mod store_db;
#[cfg(feature = "postgres")]
mod store_postgres;
#[cfg(feature = "postgres")]
mod store_postgres_client;
mod uri_template;
mod verified;

pub use checked_evaluate::{CallbackArgument, CallbackInvocation, CheckedExpression};
pub use evaluate::{
    ConditionResult, ConditionValue, EvaluationArgument, EvaluationContext, EvaluationError,
    EvaluationFrame, EvaluationMeter, EvaluationOutcome, EvaluationResult, EvaluationUsage,
    EvaluationValue, evaluate, evaluate_condition,
};
pub use inspection::{InspectionContext, InspectionError, InspectionPolicy, Inspector};
pub use mcp_content::{link_mcp_content_library, mcp_content_library};
pub use mcp_extract::{
    ExtractedCandidate, ExtractionDiagnostic, ExtractionError, ExtractionReport, ExtractionSource,
    ExtractionStatus, ExtractionUsage, TextExtractionMethod, extract_mcp_json,
};
pub use mcp_normalize::{
    NormalizedToolResult, ToolNormalizationError, ToolResultFailure, normalize_mcp_tool_result,
};
pub use mcp_protocol::{
    validate_mcp_prompt_result, validate_mcp_tool_result, validate_resource_snapshot,
};
pub use native_profile::native_profile;
pub use native_registry::{
    NativeCallContext, NativeFunction, NativeFunctionImpl, NativeRegistry, NativeRegistryError,
};
pub use run::RunStarted;
pub use runtime::{
    Attestation, Authorization, GraphRegistration, HostContext, Runtime, RuntimeConfig,
    RuntimeError, RuntimePolicy,
};
pub use runtime_type::{project_typed_value, validate_typed_value};
pub use schema_projection::SchemaProjection;
pub use uri_template::expand_uri_template;
pub use verified::{
    ExecutableVerificationError, VerifiedExecutable, verify_executable, verify_executable_owned,
};
