use crate::ParseIdentifierError;
use crate::cbor::{self as htlk_cbor, LimitKind};
use crate::digest::ParseDigestError;
use crate::record_accounting::EncodingLimitError;
use std::fmt;

/// A canonical type/port construction or decoding failure.
///
/// Descriptions and field names in errors are fixed schema terms, not submitted
/// values. Codec, identifier, and digest failures remain available as sources.
/// Display provides user-facing explanations; classify errors by their variants.
/// Consumers classifying all resource-limit failures must handle both
/// [`Self::LimitExceeded`] during conversion and [`Self::Codec`] wrapping
/// [`htlk_cbor::ErrorKind::LimitExceeded`] during codec operations.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TypeError {
    /// Underlying canonical CBOR failure, including input byte offsets.
    Codec(htlk_cbor::Error),
    /// A record/array/scalar has the wrong shape at the named schema site.
    InvalidShape(&'static str),
    /// Text is not a supported canonical built-in type name (aliases are not accepted).
    UnknownBuiltin,
    /// A tagged type array uses an unknown constructor.
    UnknownConstructor,
    /// A port contains an undeclared metadata field.
    UnknownPortField,
    /// A required port metadata field is missing.
    MissingPortField(&'static str),
    /// A union has fewer than two distinct normalized members.
    UnionCardinality,
    /// An enum contains no members.
    EmptyEnum,
    /// An enum repeats the same exact string.
    DuplicateEnumMember,
    /// The canonical record violates the stated ordering/normalization rule.
    NonCanonical(&'static str),
    /// A signature-only constructor appeared in ordinary value context.
    SignatureOnly(&'static str),
    /// A signature variable's identifier is malformed.
    Identifier(ParseIdentifierError),
    /// A schema digest is malformed.
    Digest(ParseDigestError),
    /// Building the canonical representation would exceed a codec limit.
    LimitExceeded {
        /// Resource whose ceiling was exceeded.
        limit: LimitKind,
        /// Configured ceiling.
        maximum: usize,
    },
    /// Reserving conversion/normalization storage failed.
    AllocationFailed,
}

impl From<htlk_cbor::Error> for TypeError {
    fn from(error: htlk_cbor::Error) -> Self {
        Self::Codec(error)
    }
}

impl From<EncodingLimitError> for TypeError {
    fn from(error: EncodingLimitError) -> Self {
        Self::LimitExceeded {
            limit: error.limit,
            maximum: error.maximum,
        }
    }
}

impl fmt::Display for TypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Codec(error) => write!(f, "Could not process the type or port representation: {error}"),
            Self::Identifier(error) => write!(f, "Could not process the type variable's identifier: {error}"),
            Self::Digest(error) => write!(f, "The schema type has an invalid digest: {error}"),
            Self::LimitExceeded { limit: LimitKind::DocumentBytes, maximum } => write!(f, "The type representation exceeds the configured maximum of {maximum} bytes."),
            Self::LimitExceeded { limit: LimitKind::Depth, maximum } => write!(f, "The type representation exceeds the configured maximum depth of {maximum}."),
            Self::AllocationFailed => f.write_str("Could not allocate memory to construct or normalize the type or port representation."),

            other => f.write_str(other.description_text()),
        }
    }
}

impl TypeError {
    fn description_text(&self) -> &'static str {
        match self {
            Self::InvalidShape(site) => shape(site),
            Self::MissingPortField(field) => missing(field),
            Self::NonCanonical(rule) => canonicality(rule),
            Self::SignatureOnly(kind) => signature(kind),
            other => other.category(),
        }
    }

    fn category(&self) -> &'static str {
        match self {
            Self::UnknownBuiltin => {
                "The type name is not a supported canonical built-in type name."
            },
            Self::UnknownConstructor => "The type constructor is not supported.",
            Self::UnknownPortField => "A port may contain only type and required fields.",
            Self::UnionCardinality => {
                "A union must contain at least two distinct types after normalization."
            },
            Self::EmptyEnum => "An enum must contain at least one string member.",
            Self::DuplicateEnumMember => "An enum must not contain duplicate string members.",

            _ => unreachable!("contextual type diagnostic"),
        }
    }
}

fn shape(site: &str) -> &'static str {
    const SHAPES: &[(&str, &str)] = &[
        (
            "type",
            "A type must be a built-in type name or a tagged constructor array.",
        ),
        (
            "type constructor",
            "A type constructor array must begin with a text constructor name.",
        ),
        (
            "constructor arity",
            "The type constructor has an incorrect number of arguments.",
        ),
        (
            "port record",
            "A port must be a map containing type and required fields.",
        ),
        (
            "required boolean",
            "The port's required field must be a boolean.",
        ),
        (
            "record fields",
            "Record fields must be a map from field names to port declarations.",
        ),
        ("enum members", "Enum members must be an array of strings."),
        ("enum member", "Each enum member must be a string."),
        (
            "union members",
            "Union members must be an array of type descriptions.",
        ),
        (
            "schema digest",
            "A schema type must contain a digest encoded as text.",
        ),
        (
            "type variable",
            "A type variable must contain an identifier encoded as text.",
        ),
        (
            "function parameters",
            "Function parameters must be an array of port declarations.",
        ),
    ];
    SHAPES.iter().find(|(key, _)| *key == site).map_or(
        "The type or port representation has an invalid shape.",
        |(_, description)| *description,
    )
}

fn missing(name: &str) -> &'static str {
    match name {
        "type" => "The port is missing its type field.",
        "required" => "The port is missing its required field.",
        _ => "The port is missing a required metadata field.",
    }
}

fn canonicality(name: &str) -> &'static str {
    match name {
        "enum UTF-8 ordering" => "Enum members must be sorted by their UTF-8 bytes.",
        "nested union" => {
            "A canonical union must be flattened rather than contain another union directly."
        },
        "union encoded-byte ordering/uniqueness" => {
            "Union members must be distinct and sorted by their canonical encoded bytes."
        },
        _ => "The type representation does not follow the required canonical form.",
    }
}

fn signature(name: &str) -> &'static str {
    match name {
        "var" => "Type variables are only permitted in signature declarations.",
        "function" => "Function types are only permitted in signature declarations.",
        _ => "This type constructor is only permitted in signature declarations.",
    }
}

impl std::error::Error for TypeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Codec(error) => Some(error),
            Self::Identifier(error) => Some(error),
            Self::Digest(error) => Some(error),
            _ => None,
        }
    }
}
