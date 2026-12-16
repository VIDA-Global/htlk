//! Schema resources, native validation and conservative inference.
mod catalog;
mod hints;
mod inference;
mod locations;
mod native;
mod projection;
mod resources;
pub use catalog::{
    ResolvedSchema, SchemaCatalog, SchemaClosure, SchemaReference, SchemaReferenceKind,
};
pub use inference::{
    InferenceContext, InferenceError, InferenceLimits, InferencePolicy, InferenceRevision,
    InferenceSample, InferenceSampleKind, SCHEMA_INFERENCE_PROFILE, SampleObservation,
    infer_schema,
};
pub use locations::{JSON_SCHEMA_DIALECT, SchemaLocationError, SchemaLocations};
pub use native::{
    NativeSchemaDiagnostic, NativeSchemaError, NativeSchemaOptions, NativeSchemas,
    SchemaDiagnosticLocation,
};
pub use projection::DECLARED_FIELDS;
pub use resources::{SchemaResourceError, SchemaResources, embedded_schema_base};
