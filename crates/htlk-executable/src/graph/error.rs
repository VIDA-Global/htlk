use std::fmt;
#[cfg(test)]
mod tests;

use crate::cbor as htlk_cbor;
use htlk_cbor::LimitKind;

use crate::digest::ParseDigestError;
use crate::record_accounting::EncodingLimitError;
use crate::{ExecutionOptionsError, ExpressionError, ParseIdentifierError, TypeError};

/// Graph model representation/local invariant failures and selected semantic
/// failures produced by analysis. Scope-role and endpoint-membership checks belong
/// to the analyzer, not model construction or codecs.
///
/// Resource failures may occur directly or through codec, type, expression, or
/// execution-option causes. Inspect structured variants and [`std::error::Error::source`]
/// chains rather than parsing Display text.
/// Validation-produced descriptions are fixed schema terms, not submitted data.
/// Unrecognized consumer-supplied descriptions receive generic Display prose;
/// Debug and structured inspection still expose those descriptions.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GraphRecordError {
    /// Underlying codec failure, including original input offsets.
    Codec(htlk_cbor::Error),
    /// Invalid local identifier.
    Identifier(ParseIdentifierError),
    /// Invalid referenced digest.
    Digest(ParseDigestError),
    /// Invalid data-port type.
    Type(TypeError),
    /// Invalid expression/context.
    Expression(ExpressionError),
    /// Invalid execution limits or retry policy.
    Options(ExecutionOptionsError),
    /// Incorrect array/map/scalar shape at a fixed site.
    InvalidShape(&'static str),
    /// A canonical record is missing a required field.
    MissingField(&'static str),
    /// A record contains a field outside its closed schema.
    UnknownField(&'static str),
    /// Operation tag is not a canonical operation.
    UnknownOperation,
    /// A loop/wait bound is not in 1..=i64::MAX.
    InvalidBound(&'static str),
    /// A node uses a reserved expression root as its name.
    ReservedNodeName,
    /// Analysis found an incompatible scope use role. Ordinary scopes cannot
    /// declare carried values or use carried/next endpoints. Loop bodies must
    /// have empty scope limits and literal-true preconditions and postconditions.
    InvalidScopeRole,
    /// A local node or edge ID occurs more than once.
    DuplicateId(&'static str),
    /// Canonical node/edge arrays are not in ASCII ID order.
    NonCanonicalOrder(&'static str),
    /// An edge/initializer does not identify a declared local endpoint.
    UnknownEndpoint(&'static str),
    /// A primitive node's ports violate its known operation layout.
    InvalidPorts(&'static str),
    /// Whole-record conversion exceeds a codec ceiling.
    LimitExceeded {
        /// Exhausted resource.
        limit: LimitKind,
        /// Configured ceiling.
        maximum: usize,
    },
    /// Fallible storage reservation failed.
    AllocationFailed,
}

macro_rules! wrap_error {
    ($ty:ty, $variant:ident) => {
        impl From<$ty> for GraphRecordError {
            fn from(e: $ty) -> Self {
                Self::$variant(e)
            }
        }
    };
}
wrap_error!(htlk_cbor::Error, Codec);
wrap_error!(ParseIdentifierError, Identifier);
wrap_error!(ParseDigestError, Digest);
wrap_error!(TypeError, Type);
wrap_error!(ExpressionError, Expression);
wrap_error!(ExecutionOptionsError, Options);

impl From<EncodingLimitError> for GraphRecordError {
    fn from(e: EncodingLimitError) -> Self {
        Self::LimitExceeded {
            limit: e.limit,
            maximum: e.maximum,
        }
    }
}

impl fmt::Display for GraphRecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Codec(e) => write!(
                f,
                "Could not process the graph record's CBOR representation: {e}"
            ),
            Self::Identifier(e) => write!(f, "Could not process a graph identifier: {e}"),
            Self::Digest(e) => write!(f, "A graph digest is invalid: {e}."),
            Self::Type(e) => write!(f, "Could not process a graph port or type: {e}"),
            Self::Expression(e) => write!(f, "Could not process a graph expression: {e}"),
            Self::Options(error) => options_message(f, error),
            other => other.record_message(f),
        }
    }
}

fn options_message(f: &mut fmt::Formatter<'_>, error: &ExecutionOptionsError) -> fmt::Result {
    match error {
        ExecutionOptionsError::Codec(e) => write!(f, "Could not process the graph's execution limits or retry policy: {e}"),
        ExecutionOptionsError::LimitExceeded { limit: LimitKind::DocumentBytes, maximum } => write!(f, "The graph's execution limits or retry policy exceeds the configured maximum of {maximum} bytes."),
        ExecutionOptionsError::LimitExceeded { limit: LimitKind::Depth, maximum } => write!(f, "The graph's execution limits or retry policy exceeds the configured maximum nesting depth of {maximum}."),
        _ => f.write_str("Could not process the graph's execution limits or retry policy. Inspect the source error for details."),
    }
}

impl GraphRecordError {
    fn record_message(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidShape(site) => f.write_str(shape(site)),
            Self::MissingField(field) => missing(f, field),
            Self::UnknownField(record) => f.write_str(unknown(record)),
            Self::UnknownOperation => f.write_str("The operation tag is missing or is not a recognized canonical operation tag."),
            Self::InvalidBound(field) => f.write_str(bound(field)),
            Self::ReservedNodeName => f.write_str("A node name must not use a reserved expression root or function name."),
            Self::InvalidScopeRole => f.write_str("The scope's declarations, endpoints, limits, or contracts are incompatible with its use role."),
            other => other.declaration_message(f),
        }
    }

    fn declaration_message(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateId(kind) => f.write_str(duplicate(kind)),
            Self::NonCanonicalOrder(kind) => f.write_str(order(kind)),
            Self::UnknownEndpoint(site) => f.write_str(endpoint(site)),
            Self::InvalidPorts(site) => f.write_str(ports(site)),
            Self::LimitExceeded {
                limit: LimitKind::DocumentBytes,
                maximum,
            } => write!(
                f,
                "The graph record exceeds the configured maximum of {maximum} bytes."
            ),
            Self::LimitExceeded {
                limit: LimitKind::Depth,
                maximum,
            } => write!(
                f,
                "The graph record exceeds the configured maximum nesting depth of {maximum}."
            ),
            Self::AllocationFailed => {
                f.write_str("Memory could not be allocated for the graph record.")
            },
            _ => unreachable!("handled by the outer diagnostic categories"),
        }
    }
}

fn missing(f: &mut fmt::Formatter<'_>, field: &str) -> fmt::Result {
    match field {
        "destination" | "guard" | "id" | "source" | "inputs" | "limits" | "operation"
        | "outputs" | "postconditions" | "preconditions" | "carried" | "edges" | "nodes" => {
            write!(f, "The graph record is missing the required {field} field.")
        },
        _ => f.write_str("The graph record is missing a required field."),
    }
}

fn shape(site: &str) -> &'static str {
    const MESSAGES: &[(&str, &str)] = &[
        ("identifier", "A graph identifier must be text."),
        ("digest", "A graph digest must be text."),
        (
            "constructor arity",
            "The tagged graph array has an incorrect number of elements.",
        ),
        (
            "port table",
            "Port declarations must be a map of names to ports.",
        ),
        ("source", "An edge source must be a nonempty tagged array."),
        (
            "destination",
            "An edge destination must be a nonempty tagged array.",
        ),
        (
            "source tag",
            "An edge source tag must be input, output, or carried.",
        ),
        (
            "destination tag",
            "An edge destination tag must be output, input, or next.",
        ),
        ("operation", "A node operation must be an array."),
        (
            "operation tag",
            "A node operation must begin with a text operation tag.",
        ),
        ("wait topic", "A wait topic must be text."),
        (
            "loop initializers",
            "Loop initializers must be a map from carried value names to input names.",
        ),
        ("edge", "An edge record must be a map."),
        ("node", "A node record must be a map."),
        ("scope", "A scope record must be a map."),
        ("nodes", "Node declarations must be an array."),
        ("edges", "Edge declarations must be an array."),
    ];
    MESSAGES
        .iter()
        .find(|(key, _)| *key == site)
        .map_or("The graph record has an invalid shape.", |(_, message)| {
            *message
        })
}

fn unknown(site: &str) -> &'static str {
    match site {
        "edge" => "The edge record contains a field that is not permitted.",
        "node" => "The node record contains a field that is not permitted.",
        "scope" => "The scope record contains a field that is not permitted.",
        _ => "The graph record contains a field that is not permitted.",
    }
}

fn bound(site: &str) -> &'static str {
    match site {
        "timeout_ms" => {
            "The wait timeout must be an integer from 1 through 9223372036854775807 milliseconds."
        },
        "max_iterations" => {
            "The loop iteration maximum must be an integer from 1 through 9223372036854775807."
        },
        _ => "The graph bound must be an integer from 1 through 9223372036854775807.",
    }
}

fn duplicate(site: &str) -> &'static str {
    match site {
        "node" => "Node declarations must have unique local IDs.",
        "edge" => "Edge declarations must have unique local IDs.",
        _ => "Graph declarations must have unique local IDs within their category.",
    }
}

fn order(site: &str) -> &'static str {
    match site {
        "node" => "Node declarations must be sorted by their local IDs.",
        "edge" => "Edge declarations must be sorted by their local IDs.",
        _ => "Graph declarations must be sorted by their local IDs.",
    }
}

fn endpoint(site: &str) -> &'static str {
    const MESSAGES: &[(&str, &str)] = &[
        (
            "source node",
            "The edge refers to an undeclared source node.",
        ),
        (
            "destination node",
            "The edge refers to an undeclared destination node.",
        ),
        (
            "source output",
            "The edge refers to an undeclared output on its source node.",
        ),
        (
            "destination input",
            "The edge refers to an undeclared input on its destination node.",
        ),
        (
            "scope input",
            "The edge refers to an undeclared scope input.",
        ),
        (
            "scope output",
            "The edge refers to an undeclared scope output.",
        ),
        (
            "carried source",
            "The edge source refers to an undeclared loop-carried value.",
        ),
        (
            "next destination",
            "The edge's next-value destination refers to an undeclared loop-carried value.",
        ),
        (
            "loop initializer input",
            "A loop initializer refers to an undeclared input on the loop node.",
        ),
    ];
    MESSAGES.iter().find(|(key, _)| *key == site).map_or(
        "A graph reference does not identify a declared local endpoint.",
        |(_, message)| *message,
    )
}

fn ports(site: &str) -> &'static str {
    match site {
        "primitive value output" => {
            "An Eval, MCP, or wait node must have exactly one output named value; MCP and wait nodes must declare it as required."
        },
        "wait request input" => {
            "A wait node must have exactly one input named request, declared as required JSON."
        },
        "MCP arguments input" => {
            "An MCP node must have no inputs or exactly one required input named arguments."
        },
        _ => "The node's ports do not match its operation's requirements.",
    }
}

impl std::error::Error for GraphRecordError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Codec(e) => Some(e),
            Self::Identifier(e) => Some(e),
            Self::Digest(e) => Some(e),
            Self::Type(e) => Some(e),
            Self::Expression(e) => Some(e),
            Self::Options(e) => Some(e),
            _ => None,
        }
    }
}
