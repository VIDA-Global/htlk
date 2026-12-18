use crate::cbor::{self as htlk_cbor, LimitKind};
use crate::digest::ParseDigestError;
use crate::record_accounting::EncodingLimitError;
use crate::{ParseIdentifierError, TypeError};
use std::fmt;

/// Expression/template representation and conversion failures, plus selected
/// semantic failures returned by analyzer checks.
///
/// Construction normalizes representation and canonical ingress validates it;
/// neither establishes contextual legality. The analyzer checks reference
/// permissions and template declaration/slot coverage at their actual use sites,
/// returning [`Self::ForbiddenReference`] or [`Self::TemplateParameterMismatch`].
/// Limit failures can be direct conversion errors ([`Self::LimitExceeded`]),
/// wrapped codec errors ([`Self::Codec`]), or nested through a template parameter's
/// [`TypeError`] ([`Self::Type`]). Wrapped errors retain their source chains and
/// codec offsets. Validation retains only static schema descriptions, never
/// submitted document contents, names, regex patterns, or literal values.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExpressionError {
    /// Underlying canonical CBOR failure, with original offsets.
    Codec(htlk_cbor::Error),
    /// Malformed identifier.
    Identifier(ParseIdentifierError),
    /// Malformed digest.
    Digest(ParseDigestError),
    /// Invalid template parameter port/type record.
    Type(TypeError),
    /// Incorrect record/array/scalar shape at a fixed schema site.
    InvalidShape(&'static str),
    /// Unknown expression constructor.
    UnknownConstructor,
    /// Unknown function-identity form or core function.
    UnknownFunction,
    /// Index outside the nonnegative signed-i64 range.
    InvalidIndex,
    /// Unknown or repeated regex flags.
    InvalidRegexFlags,
    /// Duplicate exact record/argument/parameter name.
    DuplicateField,
    /// Canonical ingress violated a normalization rule.
    NonCanonical(&'static str),
    /// A reference/outcome category is forbidden at this expression location.
    ForbiddenReference(&'static str),
    /// Template parameter type is not string, integer, float, or Boolean.
    InvalidTemplateParameter,
    /// Parameter names do not exactly cover distinct template slots.
    TemplateParameterMismatch,
    /// Conversion would exceed a codec ceiling.
    LimitExceeded {
        /// Exhausted resource.
        limit: LimitKind,
        /// Configured ceiling.
        maximum: usize,
    },
    /// Fallible storage reservation failed.
    AllocationFailed,
}

impl From<htlk_cbor::Error> for ExpressionError {
    fn from(e: htlk_cbor::Error) -> Self {
        Self::Codec(e)
    }
}

impl From<ParseIdentifierError> for ExpressionError {
    fn from(e: ParseIdentifierError) -> Self {
        Self::Identifier(e)
    }
}

impl From<ParseDigestError> for ExpressionError {
    fn from(e: ParseDigestError) -> Self {
        Self::Digest(e)
    }
}

impl From<TypeError> for ExpressionError {
    fn from(e: TypeError) -> Self {
        Self::Type(e)
    }
}

impl From<EncodingLimitError> for ExpressionError {
    fn from(e: EncodingLimitError) -> Self {
        Self::LimitExceeded {
            limit: e.limit,
            maximum: e.maximum,
        }
    }
}

impl fmt::Display for ExpressionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Codec(e) => write!(
                f,
                "Could not process the expression or template CBOR representation: {e}"
            ),
            Self::Identifier(e) => write!(
                f,
                "Could not process an expression or template identifier: {e}"
            ),
            Self::Digest(e) => write!(f, "An expression digest is invalid: {e}."),
            Self::Type(e) => write!(
                f,
                "Could not process a template parameter's port or type: {e}"
            ),
            Self::InvalidShape(site) => f.write_str(shape_message(site)),
            Self::LimitExceeded {
                limit: LimitKind::DocumentBytes,
                maximum,
            } => write!(
                f,
                "The expression or template representation exceeds the configured maximum of {maximum} bytes."
            ),
            Self::LimitExceeded {
                limit: LimitKind::Depth,
                maximum,
            } => write!(
                f,
                "The expression or template representation exceeds the configured maximum nesting depth of {maximum}."
            ),
            Self::AllocationFailed => f.write_str(
                "Memory could not be allocated for the expression or template representation.",
            ),

            other => f.write_str(other.message()),
        }
    }
}

impl ExpressionError {
    fn message(&self) -> &'static str {
        match self {
            Self::NonCanonical(rule) => canonicality(rule),
            Self::ForbiddenReference(kind) => forbidden(kind),
            other => other.category(),
        }
    }

    fn category(&self) -> &'static str {
        match self {
            Self::UnknownConstructor => "The expression constructor is not recognized.",
            Self::UnknownFunction => {
                "The function identity form or core function is not recognized."
            },
            Self::InvalidIndex => {
                "A projection index must be an integer from 0 through 9223372036854775807."
            },
            Self::InvalidRegexFlags => "Regex flags may contain i, m, and s, each at most once.",
            Self::DuplicateField => {
                "Expression record fields, render arguments, and template parameters must have unique names."
            },
            Self::InvalidTemplateParameter => {
                "Template parameters must have type string, integer, float, or boolean."
            },
            Self::TemplateParameterMismatch => {
                "Template parameter declarations must exactly cover the distinct substitution slots."
            },

            _ => unreachable!("contextual expression diagnostic"),
        }
    }
}

fn canonicality(rule: &str) -> &'static str {
    match rule {
        "regex flag order" => "Regex flags must appear in i, m, s order.",
        "get on reference" => {
            "A projection of a named reference must be folded into the reference's path."
        },
        "nested get" => "Nested projections must be combined into a single projection path.",
        "record field UTF-8 order" => {
            "Record fields must be sorted by the UTF-8 bytes of their decoded names."
        },
        "template literal segments" => {
            "Template text segments must be nonempty, and adjacent text segments must be joined."
        },
        _ => "The expression or template representation is not in canonical form.",
    }
}

fn forbidden(kind: &str) -> &'static str {
    match kind {
        "input" => "Input references are not permitted at this expression use site.",
        "output" => "Node output references are not permitted at this expression use site.",
        "scope_output" => {
            "Proposed output references are not permitted at this expression use site."
        },
        "carried" => "Loop-carried value references are not permitted at this expression use site.",
        "next" => "Proposed next-value references are not permitted at this expression use site.",
        "node outcome" => "Node outcome inspection is not permitted at this expression use site.",
        _ => "This reference category is not permitted at this expression use site.",
    }
}

const SHAPE_MESSAGES: &[(&str, &str)] = &[
    (
        "identifier",
        "An expression or template identifier must be text.",
    ),
    ("digest", "An expression digest must be text."),
    (
        "constructor arity",
        "The tagged array or record field pair has an incorrect number of elements.",
    ),
    (
        "core function arity",
        "The core function requires exactly one argument.",
    ),
    (
        "nonempty get path",
        "A projection must select at least one field or index.",
    ),
    (
        "scalar literal",
        "A scalar literal must be text, an integer, a float, a boolean, null, or bytes.",
    ),
    ("path", "A projection path must be an array."),
    (
        "path step",
        "A projection path step must be a text field name or an integer index.",
    ),
    (
        "value reference",
        "A value reference must be a nonempty tagged array.",
    ),
    (
        "reference tag",
        "A value reference tag must be one of input, output, scope_output, carried, or next.",
    ),
    ("function id", "A function identity must be an array."),
    ("function tag", "A function identity tag must be text."),
    ("core function", "A core function name must be text."),
    ("expression", "An expression must be an array."),
    (
        "expression tag",
        "An expression must begin with a text constructor tag.",
    ),
    ("regex pattern", "A regex pattern must be text."),
    ("regex flags", "Regex flags must be text."),
    (
        "expression list",
        "Expression elements or arguments must be an array.",
    ),
    (
        "record expression fields",
        "Record expression fields must be an array of name-expression pairs.",
    ),
    (
        "record expression pair",
        "A record expression field must be an array containing its name and expression.",
    ),
    ("record key", "A record expression field name must be text."),
    (
        "call arguments",
        "Function call arguments must be an array.",
    ),
    (
        "render arguments",
        "Template render arguments must be a map of names to expressions.",
    ),
    ("template record", "A template record must be a map."),
    (
        "template fields",
        "A template record must contain exactly the parameters and parts fields.",
    ),
    (
        "template parameters",
        "Template parameters must be a map of names to port declarations.",
    ),
    ("template parts", "Template parts must be an array."),
    (
        "template part",
        "A template part must be text or a two-element slot array containing the slot tag and a parameter name.",
    ),
];

fn shape_message(site: &str) -> &'static str {
    SHAPE_MESSAGES.iter().find(|(key, _)| *key == site).map_or(
        "The expression or template representation has an invalid shape.",
        |(_, text)| *text,
    )
}

impl std::error::Error for ExpressionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Codec(e) => Some(e),
            Self::Identifier(e) => Some(e),
            Self::Digest(e) => Some(e),
            Self::Type(e) => Some(e),
            _ => None,
        }
    }
}
