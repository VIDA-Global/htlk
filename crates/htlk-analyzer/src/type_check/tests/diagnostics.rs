use super::*;
use ExpressionTypeError as Error;
use std::error::Error as _;

fn classified<T>(error: Error, family: &str, cause: &T)
where
    T: std::error::Error + PartialEq + 'static,
{
    assert_eq!(error.diagnostic_code(), family);
    assert_eq!(error.source().unwrap().downcast_ref::<T>(), Some(cause));
    assert!(!error.to_string().is_empty());
}

#[test]
fn expression_failures_retain_typed_causes_across_compiler_diagnostic_families() {
    let schema = crate::NativeSchemaError::ObjectRootRequired;
    classified(Error::Schema(Box::new(schema.clone())), "C_SCHEMA", &schema);
    let regex = crate::RegexError::Syntax;
    classified(Error::Regex(regex), "C_REGEX", &regex);
    let malformed = htlk_cbor::decode(&[0xff], &Limits::default()).unwrap_err();
    classified(malformed.clone().into(), "C_SERIALIZATION", &malformed);
    let expression = crate::ExpressionError::TemplateParameterMismatch;
    classified(expression.clone().into(), "C_SCOPE", &expression);
    let value = crate::TypeError::UnknownBuiltin;
    classified(value.clone().into(), "C_TYPE", &value);
    let metadata = crate::MetadataError::UndeclaredTypeVariable;
    classified(metadata.clone().into(), "C_LIBRARY", &metadata);
}

#[test]
fn name_resolution_diagnostics_distinguish_missing_values_libraries_and_templates() {
    for (failure, family) in [
        (Error::UnknownReference, "C_NAME"),
        (Error::UnknownOutcome, "C_NAME"),
        (Error::UnknownLibrary, "C_LIBRARY"),
        (Error::UnknownFunction, "C_LIBRARY"),
        (Error::IdentityMismatch, "C_LIBRARY"),
        (Error::UnknownTemplate, "C_PROMPT"),
        (InferenceLimit, "C_SERIALIZATION"),
        (Error::UnresolvedGeneric, "C_TYPE"),
    ] {
        assert_eq!(failure.diagnostic_code(), family);
        assert!(failure.source().is_none());
    }
}
