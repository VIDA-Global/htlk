#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

use error::LinkageError as DocumentError;
use htlk_executable::*;

mod analyzed;
mod binding_validation;
mod context;
mod diagnostic;
mod error;
mod graph_verify;
mod implementation;
mod linkage;
mod linked;
mod mcp_protocol;
mod regex;
mod schema;
mod structure;
mod type_check;

pub use analyzed::{AnalyzedDocument, DocumentAnalysisError, analyze_document};
pub use context::check_expression_context;
pub use context::check_function_signature;
pub use context::check_prompt_template;
pub use diagnostic::{AnalysisDiagnostic, AnalysisLocation, DiagnosticSeverity, LinkageDiagnostic};
pub use error::LinkageError;
pub use graph_verify::{
    BindingPlan, EdgeBoundaryPlan, ExpressionSite, GraphVerification, GraphVerificationError,
    ScopeGraphPlan, ScopeUse, ScopeVerificationError, ScopeVerificationErrorKind, WaitVertex,
    verify_graphs, verify_scope_graph,
};
pub use implementation::implementation_digest;
pub use linkage::DocumentAnalysis;
pub use linked::LinkedDocument;
pub use mcp_protocol::{MCP_SCHEMA_URI, mcp_schema_validators};
pub use mcp_protocol::{
    McpDescriptorKind, McpMessageKind, McpValidationError, validate_mcp_descriptor,
    validate_mcp_message,
};
pub use regex::{RegexError, RegexOptions, compile_regex, validate_regex};
pub use schema::*;
pub use structure::{StructuralLimit, StructuralSummary};
pub use type_check::CallbackCompatibility;
pub use type_check::callback_compatibility;
pub use type_check::{
    ExpressionAnalysis, ExpressionAnalysisOptions, ExpressionCallType, ExpressionCallbackType,
    ExpressionDiagnostic, ExpressionNodeType, ExpressionTypeEnvironment, ExpressionTypeError,
    RuntimeTypeCheck, RuntimeTypeCheckKind, check_condition, check_expression,
    check_expression_diagnostic, check_expression_with_options, check_expression_with_schemas,
};
