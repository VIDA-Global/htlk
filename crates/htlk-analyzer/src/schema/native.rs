//! Native JSON Schema validation with offline, context-preserving compilation.

use crate::digest::{Digest, hash_bytes};
use crate::{
    EngineIdentity, JsonDocument, JsonError, JsonPointer, MetadataError, SchemaCatalog,
    SchemaLocations, SchemaResourceError, SchemaResources,
};
use htlk_cbor::{Limits, Value};
use htlk_executable::cbor as htlk_cbor;
use serde::Deserialize;
use serde_json::Value as Json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

/// Supported native backend controls. These are not a whole-validation fuel or
/// deadline guarantee. The linear regex backend rejects unsupported ECMA features.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeSchemaOptions {
    /// Maximum UTF-8 bytes in an individual schema regex pattern.
    pub max_pattern_bytes: usize,
    /// Native regex compiler size ceiling per pattern.
    pub max_regex_compiled_bytes: usize,
}

impl Default for NativeSchemaOptions {
    fn default() -> Self {
        let regex = crate::RegexOptions::default();
        Self {
            max_pattern_bytes: regex.max_pattern_bytes,
            max_regex_compiled_bytes: regex.max_compiled_bytes,
        }
    }
}

struct Root {
    validator: jsonschema::Validator,
    digest: Digest,
    object_only: bool,
}

/// Ready-to-use native validators for a complete supplied schema catalog.
/// Original JCS documents retain their identities. Only private compiler copies
/// have resource URIs replaced with opaque keys to preserve HTLK URI resolution.
pub struct NativeSchemas {
    roots: BTreeMap<String, Root>,
    schema_types: BTreeMap<Digest, String>,
    catalog: SchemaCatalog,
}

fn diagnostic_root<'a>(
    catalog: &'a SchemaCatalog,
    uri: &str,
    limits: &Limits,
    location: &mut Option<SchemaDiagnosticLocation>,
) -> Result<&'a JsonDocument, NativeSchemaError> {
    let original = catalog
        .document(uri)
        .ok_or(NativeSchemaError::UnknownRoot)?;
    *location = Some(SchemaDiagnosticLocation {
        document: original.digest(),
        pointer: JsonPointer::new("", limits).map_err(SchemaResourceError::from)?,
    });
    Ok(original)
}

struct Preparation<'a> {
    catalog: &'a SchemaCatalog,
    options: NativeSchemaOptions,
    limits: &'a Limits,
    location: &'a mut Option<SchemaDiagnosticLocation>,
    projection: super::projection::ProjectionAdmission,
}

impl Preparation<'_> {
    fn documents(&mut self, uris: &[&str]) -> Result<BTreeMap<String, Json>, NativeSchemaError> {
        let mut documents = BTreeMap::new();
        let mut plan_size = PlanSize {
            total: 0,
            limits: self.limits,
        };
        for uri in uris {
            let native = self.prepare(uri)?;
            serde_json::to_writer(&mut plan_size, &native)
                .map_err(|_| NativeSchemaError::CompilationInputLimit)?;
            documents.insert((*uri).to_owned(), native);
        }
        Ok(documents)
    }

    fn prepare(&mut self, uri: &str) -> Result<Json, NativeSchemaError> {
        let limits = self.limits;
        let document = self
            .catalog
            .document(uri)
            .ok_or(SchemaResourceError::UnknownDocument)?;
        *self.location = Some(SchemaDiagnosticLocation {
            document: document.digest(),
            pointer: JsonPointer::new("", limits).map_err(SchemaResourceError::from)?,
        });
        let locations =
            SchemaLocations::new(document, limits).map_err(SchemaResourceError::from)?;
        let resources = SchemaResources::new(document, uri, limits)?;
        let mut native = parse(document, limits)?;

        self.check(document, &locations, &native)?;
        for pointer in locations.pointers() {
            self.locate(document, pointer);
            let Some(map) = native
                .pointer_mut(&pointer.to_string())
                .and_then(Json::as_object_mut)
            else {
                continue;
            };

            self.rewrite(map, uri, pointer, &resources)?;
        }
        Ok(native)
    }

    fn locate(&mut self, document: &JsonDocument, pointer: &JsonPointer) {
        *self.location = Some(SchemaDiagnosticLocation {
            document: document.digest(),
            pointer: pointer.clone(),
        });
    }

    fn check(
        &mut self,
        document: &JsonDocument,
        locations: &SchemaLocations,
        native: &Json,
    ) -> Result<(), NativeSchemaError> {
        for pointer in locations.pointers() {
            self.locate(document, pointer);
            let value = pointer
                .resolve(document)
                .map_err(SchemaResourceError::from)?;
            check_profile(value, self.options)?;
        }
        jsonschema::draft202012::meta::validate(native).map_err(|error| {
            if let Ok(pointer) = JsonPointer::new(error.instance_path().as_str(), self.limits) {
                *self.location = Some(SchemaDiagnosticLocation {
                    document: document.digest(),
                    pointer,
                });
            }
            NativeSchemaError::InvalidSchema
        })?;
        Ok(())
    }

    fn rewrite(
        &mut self,
        map: &mut serde_json::Map<String, Json>,
        uri: &str,
        pointer: &JsonPointer,
        resources: &SchemaResources,
    ) -> Result<(), NativeSchemaError> {
        // Optional unknown annotations do not affect validation. Strip
        // them from compiler copies so legacy keyword extensions cannot
        // introduce resources absent from the standard location index.
        map.retain(|key, _| standard_keyword(key));
        // Private, non-asserting annotations preserve declared-field
        // presence through the native evaluator's reference/dynamic scope.
        // Authored unknown annotations were removed above, so they cannot
        // impersonate this marker. Original JCS bytes are unchanged.
        let fields = self
            .projection
            .fields(self.catalog, uri, pointer, self.limits)?
            .into_iter()
            .map(Json::String)
            .collect();
        map.insert(
            super::projection::DECLARED_FIELDS.into(),
            Json::Array(fields),
        );
        if pointer.tokens().is_empty() || map.contains_key("$id") {
            map.insert(
                "$id".into(),
                Json::String(internal_uri(
                    resources
                        .base_uri(pointer)
                        .ok_or(SchemaResourceError::UnknownLocation)?,
                )),
            );
        }
        for key in ["$ref", "$dynamicRef"] {
            if let Some(Json::String(reference)) = map.get(key) {
                let absolute = resources.reference_uri(pointer, reference, self.limits)?;
                let (resource, fragment) = absolute.split_once('#').unwrap_or((&absolute, ""));
                let linked = if absolute.contains('#') {
                    format!("{}#{fragment}", internal_uri(resource))
                } else {
                    internal_uri(resource)
                };
                map.insert(key.into(), Json::String(linked));
            }
        }
        Ok(())
    }
}

impl NativeSchemas {
    /// Borrow an original document by an already compiled retrieval root.
    /// This lookup never resolves a URI externally.
    pub fn admitted_document(&self, uri: &str) -> Option<&JsonDocument> {
        self.roots.get(uri)?;
        self.catalog.document(uri)
    }

    /// Return bounded, sorted instance and schema pointer pairs for violations.
    ///
    /// # Errors
    /// Fails for unknown roots, invalid instances, exhausted diagnostic space or
    /// backend failures. Results are never silently truncated.
    pub fn validation_paths(
        &self,
        uri: &str,
        value: &Value,
        limits: &Limits,
    ) -> Result<Vec<(String, String)>, NativeSchemaError> {
        let root = self.roots.get(uri).ok_or(NativeSchemaError::UnknownRoot)?;
        let instance = parse(&JsonDocument::from_value(value, limits)?, limits)?;
        let mut remaining = limits.max_document_bytes;
        let mut paths = Vec::new();
        for error in root.validator.iter_errors(&instance) {
            engine_error(&error)?;
            let instance = error.instance_path().as_str();
            let schema = error.schema_path().as_str();
            remaining = remaining
                .checked_sub(
                    instance
                        .len()
                        .saturating_add(schema.len())
                        .saturating_add(2),
                )
                .ok_or(NativeSchemaError::AdmissionLimit)?;
            paths.push((instance.to_owned(), schema.to_owned()));
        }
        paths.sort_unstable();
        Ok(paths)
    }

    /// Compiles all supplied schema documents without filesystem/network retrieval.
    /// Validates standard keyword shapes, supported vocabularies and regex limits.
    ///
    /// # Errors
    /// Returns invalid/unsupported schemas, unavailable references, options, or
    /// input/index limits. Native whole-validation instruction limits are not exposed.
    pub fn compile(
        catalog: &SchemaCatalog,
        options: NativeSchemaOptions,
        limits: &Limits,
    ) -> Result<Self, NativeSchemaError> {
        Self::compile_diagnostic(catalog, options, limits).map_err(|diagnostic| diagnostic.error)
    }

    /// Compiles with original schema-document/pointer locations on failures.
    ///
    /// # Errors
    /// Returns redacted schema/profile/resource errors and their location when known.
    pub fn compile_diagnostic(
        catalog: &SchemaCatalog,
        options: NativeSchemaOptions,
        limits: &Limits,
    ) -> Result<Self, NativeSchemaDiagnostic> {
        let mut location = None;
        Self::compile_at(catalog, options, limits, &mut location)
            .map_err(|error| NativeSchemaDiagnostic { location, error })
    }

    fn compile_at(
        catalog: &SchemaCatalog,
        options: NativeSchemaOptions,
        limits: &Limits,
        location: &mut Option<SchemaDiagnosticLocation>,
    ) -> Result<Self, NativeSchemaError> {
        if options.max_pattern_bytes == 0 || options.max_regex_compiled_bytes == 0 {
            return Err(NativeSchemaError::InvalidOptions);
        }
        let uris: Vec<_> = catalog.retrieval_uris().collect();
        catalog.reference_closure(&uris, limits)?;

        let documents = Preparation {
            catalog,
            options,
            limits,
            location,
            projection: Default::default(),
        }
        .documents(&uris)?;
        Self::compile_roots(catalog, options, limits, location, &documents)
    }

    fn compile_roots(
        catalog: &SchemaCatalog,
        options: NativeSchemaOptions,
        limits: &Limits,
        location: &mut Option<SchemaDiagnosticLocation>,
        documents: &BTreeMap<String, Json>,
    ) -> Result<Self, NativeSchemaError> {
        let mut registry = jsonschema::Registry::new()
            .draft(jsonschema::Draft::Draft202012)
            .retriever(NoRetrieval);
        *location = None;
        for (uri, schema) in documents {
            registry = registry
                .add(internal_uri(uri), schema)
                .map_err(|_| NativeSchemaError::InvalidSchema)?;
        }
        let registry = registry
            .prepare()
            .map_err(|_| NativeSchemaError::InvalidSchema)?;
        let mut roots = BTreeMap::new();
        let mut schema_types = BTreeMap::new();
        let mut admission_bytes = 0usize;
        for (uri, schema) in documents {
            let original = diagnostic_root(catalog, uri, limits, location)?;
            if crate::embedded_schema_base(original, limits)? == *uri {
                schema_types.insert(original.digest(), uri.clone());
            }
            let object_only = object_root(catalog, uri, limits, &mut admission_bytes)?;
            let validator = jsonschema::options()
                .with_draft(jsonschema::Draft::Draft202012)
                .with_registry(&registry)
                .with_base_uri(internal_uri(uri))
                .offline()
                .should_validate_formats(false)
                .with_pattern_options(
                    jsonschema::PatternOptions::regex()
                        .size_limit(options.max_regex_compiled_bytes)
                        .dfa_size_limit(options.max_regex_compiled_bytes),
                )
                .build(schema)
                .map_err(|_| NativeSchemaError::InvalidSchema)?;
            roots.insert(
                uri.clone(),
                Root {
                    validator,
                    digest: original.digest(),
                    object_only,
                },
            );
        }
        Ok(Self {
            roots,
            schema_types,
            catalog: catalog.clone(),
        })
    }

    /// Validates a JSON instance without mutating it or inserting defaults.
    ///
    /// # Errors
    /// Returns unknown root, input limits, or native engine failures. `Ok(false)`
    /// means ordinary instance rejection, not an operational timeout or budget failure.
    pub fn validate(
        &self,
        root_uri: &str,
        instance: &JsonDocument,
        limits: &Limits,
    ) -> Result<bool, NativeSchemaError> {
        let root = self
            .roots
            .get(root_uri)
            .ok_or(NativeSchemaError::UnknownRoot)?;
        let instance = parse(instance, limits)?;
        match root.validator.validate(&instance) {
            Ok(()) => Ok(true),
            Err(error) => {
                engine_error(&error)?;
                Ok(false)
            },
        }
    }

    /// Applies JSON numeric semantics to a native value through a bounded temporary
    /// JSON representation; the caller's native integer/float/absence data is unchanged.
    ///
    /// # Errors
    /// Returns unsupported native JSON values, input limits, or validation failures.
    pub fn validate_value(
        &self,
        root_uri: &str,
        instance: &Value,
        limits: &Limits,
    ) -> Result<bool, NativeSchemaError> {
        self.validate(
            root_uri,
            &JsonDocument::from_value(instance, limits)?,
            limits,
        )
    }

    /// Confirms the draft's callable-root admission rule: an explicit object
    /// constraint at the root or along a direct static reference chain.
    ///
    /// # Errors
    /// Returns an unknown root or a missing enforceable object-root constraint.
    pub fn require_object_root(&self, root_uri: &str) -> Result<(), NativeSchemaError> {
        if self
            .roots
            .get(root_uri)
            .ok_or(NativeSchemaError::UnknownRoot)?
            .object_only
        {
            Ok(())
        } else {
            Err(NativeSchemaError::ObjectRootRequired)
        }
    }

    /// Original JCS identity of a compiled retrieval root.
    pub fn document_digest(&self, root_uri: &str) -> Option<Digest> {
        self.roots.get(root_uri).map(|r| r.digest)
    }

    /// Validates a schema-typed native value at its prescribed embedded root,
    /// preserving the original native representation.
    ///
    /// # Errors
    /// Returns missing prescribed root, input limits, or native engine failure.
    pub fn validate_schema_value(
        &self,
        schema: &Digest,
        value: &Value,
        limits: &Limits,
    ) -> Result<bool, NativeSchemaError> {
        let uri = self
            .schema_types
            .get(schema)
            .ok_or(NativeSchemaError::UnknownRoot)?;
        self.validate_value(uri, value, limits)
    }

    /// Validates bounded JSON against a prescribed immutable schema root.
    ///
    /// # Errors
    /// Returns missing root, input limits or native engine failures.
    pub fn validate_schema_document(
        &self,
        schema: &Digest,
        value: &JsonDocument,
        limits: &Limits,
    ) -> Result<bool, NativeSchemaError> {
        let uri = self
            .schema_types
            .get(schema)
            .ok_or(NativeSchemaError::UnknownRoot)?;
        self.validate(uri, value, limits)
    }

    /// Whether a digest identifies a compiled prescribed schema root.
    pub fn has_schema_type(&self, schema: &Digest) -> bool {
        self.schema_types.contains_key(schema)
    }

    pub(crate) fn projection_hint(
        &self,
        schema: &Digest,
        path: &[crate::PathStep],
        limits: &Limits,
    ) -> Result<(crate::Port, usize), NativeSchemaError> {
        let uri = self
            .schema_types
            .get(schema)
            .ok_or(NativeSchemaError::UnknownRoot)?;
        super::hints::projection_hint(&self.catalog, uri, path, limits)
    }

    /// Writes native evaluation annotations for an already valid root instance.
    /// Runtime integrations supply a bounded writer and meter value conversion.
    ///
    /// # Errors
    /// Returns missing root, invalid instance, input limits or output failures.
    pub fn projection_evaluation(
        &self,
        schema: &Digest,
        instance: &JsonDocument,
        output: &mut impl std::io::Write,
        limits: &Limits,
    ) -> Result<(), NativeSchemaError> {
        let uri = self
            .schema_types
            .get(schema)
            .ok_or(NativeSchemaError::UnknownRoot)?;
        let root = self.roots.get(uri).ok_or(NativeSchemaError::UnknownRoot)?;
        let value = parse(instance, limits)?;
        let evaluation = root.validator.evaluate(&value);
        if !evaluation.is_valid() {
            return Err(NativeSchemaError::EngineFailure);
        }
        serde_json::to_writer(output, &evaluation.hierarchical())
            .map_err(|_| NativeSchemaError::EngineFailure)
    }

    /// Native implementation/profile identity (not a hash of caller-supplied schemas).
    ///
    /// # Errors
    /// Returns codec bounds on the identity record.
    pub fn identity(limits: &Limits) -> Result<EngineIdentity, MetadataError> {
        EngineIdentity::new(
            "htlk.native-jsonschema".into(),
            "0.62.0/adapter-0.1".into(),
            "2020-12;format-annotation;ecma-linear".into(),
            crate::implementation_digest(),
            limits,
        )
    }
}

fn parse(document: &JsonDocument, limits: &Limits) -> Result<Json, NativeSchemaError> {
    JsonDocument::decode(document.as_bytes(), limits)?;
    let mut deserializer = serde_json::Deserializer::from_slice(document.as_bytes());
    // The HTLK decoder already enforced the supported finite JSON depth ceiling.
    deserializer.disable_recursion_limit();
    Json::deserialize(&mut deserializer).map_err(|_| NativeSchemaError::EngineFailure)
}

struct PlanSize<'a> {
    total: usize,
    limits: &'a Limits,
}

impl std::io::Write for PlanSize<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.total = self
            .total
            .checked_add(bytes.len())
            .ok_or_else(|| std::io::Error::other("schema plan size overflow"))?;
        if self.total > self.limits.max_document_bytes {
            return Err(std::io::Error::other("schema plan byte limit"));
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn internal_uri(uri: &str) -> String {
    format!("urn:htlk:native-schema:{}", hash_bytes(uri.as_bytes()))
}

fn check_vocabulary(v: &Value) -> Result<(), NativeSchemaError> {
    let Value::Map(v) = v else {
        return Err(NativeSchemaError::InvalidSchema);
    };
    for (uri, required) in v.iter() {
        let parsed = iri_string::types::UriReferenceStr::new(uri)
            .map_err(|_| NativeSchemaError::InvalidSchema)?;
        if parsed.scheme_str().is_none() {
            return Err(NativeSchemaError::InvalidSchema);
        }
        let Value::Bool(required) = required else {
            return Err(NativeSchemaError::InvalidSchema);
        };
        if *required
            && ![
                "core",
                "applicator",
                "unevaluated",
                "validation",
                "meta-data",
                "format-annotation",
                "content",
            ]
            .iter()
            .any(|v| {
                uri.strip_suffix('#').unwrap_or(uri)
                    == format!("https://json-schema.org/draft/2020-12/vocab/{v}")
            })
        {
            return Err(NativeSchemaError::UnsupportedVocabulary);
        }
    }
    Ok(())
}

fn check_profile(value: &Value, options: NativeSchemaOptions) -> Result<(), NativeSchemaError> {
    let Value::Map(m) = value else {
        return Ok(());
    };
    if let Some(v) = m.get("$vocabulary") {
        check_vocabulary(v)?;
    }
    if let Some(Value::Text(pattern)) = m.get("pattern") {
        pattern_limit(pattern, options)?;
    }
    if let Some(Value::Map(patterns)) = m.get("patternProperties") {
        for (pattern, _) in patterns.iter() {
            pattern_limit(pattern, options)?;
        }
    }
    Ok(())
}

fn pattern_limit(pattern: &str, options: NativeSchemaOptions) -> Result<(), NativeSchemaError> {
    if pattern.len() > options.max_pattern_bytes {
        return Err(NativeSchemaError::PatternLimit);
    }
    // Probe each declared pattern, including definitions not selected by the
    // current entry root. Unsupported syntax must fail compilation, not wait for
    // a future dynamic reference or become an ignored annotation.
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .offline()
        .with_pattern_options(
            jsonschema::PatternOptions::regex()
                .size_limit(options.max_regex_compiled_bytes)
                .dfa_size_limit(options.max_regex_compiled_bytes),
        )
        .build(&serde_json::json!({"pattern":pattern}))
        .map_err(|_| NativeSchemaError::InvalidSchema)?;
    Ok(())
}

fn standard_keyword(key: &str) -> bool {
    matches!(
        key,
        "$id"
            | "$schema"
            | "$vocabulary"
            | "$anchor"
            | "$dynamicAnchor"
            | "$ref"
            | "$dynamicRef"
            | "$defs"
            | "$comment"
            | "type"
            | "enum"
            | "const"
            | "multipleOf"
            | "minimum"
            | "maximum"
            | "exclusiveMinimum"
            | "exclusiveMaximum"
            | "minLength"
            | "maxLength"
            | "pattern"
            | "minItems"
            | "maxItems"
            | "uniqueItems"
            | "minContains"
            | "maxContains"
            | "minProperties"
            | "maxProperties"
            | "required"
            | "dependentRequired"
            | "allOf"
            | "anyOf"
            | "oneOf"
            | "not"
            | "if"
            | "then"
            | "else"
            | "properties"
            | "patternProperties"
            | "additionalProperties"
            | "dependentSchemas"
            | "propertyNames"
            | "items"
            | "prefixItems"
            | "contains"
            | "unevaluatedItems"
            | "unevaluatedProperties"
            | "format"
            | "title"
            | "description"
            | "default"
            | "deprecated"
            | "readOnly"
            | "writeOnly"
            | "examples"
            | "contentEncoding"
            | "contentMediaType"
            | "contentSchema"
    )
}

fn object_root(
    catalog: &SchemaCatalog,
    root_uri: &str,
    limits: &Limits,
    bytes: &mut usize,
) -> Result<bool, NativeSchemaError> {
    let empty = JsonPointer::new("", limits).map_err(SchemaResourceError::from)?;
    let mut uri = root_uri;
    let mut pointer = &empty;
    let mut value = catalog
        .document(uri)
        .ok_or(NativeSchemaError::UnknownRoot)?
        .value();
    let mut seen = BTreeSet::new();
    loop {
        // One visit marker plus the URI and pointer token text.
        for amount in [1, uri.len()]
            .into_iter()
            .chain(pointer.tokens().iter().map(String::len))
        {
            *bytes = bytes
                .checked_add(amount)
                .ok_or(NativeSchemaError::AdmissionLimit)?;
            if *bytes > limits.max_document_bytes {
                return Err(NativeSchemaError::AdmissionLimit);
            }
        }
        if !seen.insert((uri, pointer.tokens())) {
            return Ok(false);
        }
        let Value::Map(m) = value else {
            return Ok(false);
        };
        if matches!(m.get("type"), Some(Value::Text(t)) if t == "object") {
            return Ok(true);
        }
        let Some(Value::Text(reference)) = m.get("$ref") else {
            return Ok(false);
        };
        let target = catalog.resolve(uri, pointer, reference, limits)?;
        uri = target.retrieval_uri();
        pointer = target.pointer();
        value = target.value();
    }
}

fn engine_error(error: &jsonschema::ValidationError<'_>) -> Result<(), NativeSchemaError> {
    use jsonschema::error::ValidationErrorKind as K;
    match error.kind() {
        // jsonschema 0.62 reports unfinished regex matches through this variant.
        K::BacktrackLimitExceeded { .. } | K::Referencing(_) => {
            Err(NativeSchemaError::EngineFailure)
        },
        K::AnyOf { context } | K::OneOfMultipleValid { context } | K::OneOfNotValid { context } => {
            for errors in context {
                for error in errors {
                    engine_error(error)?;
                }
            }
            Ok(())
        },
        K::PropertyNames { error } => engine_error(error),
        _ => Ok(()),
    }
}

struct NoRetrieval;

impl jsonschema::Retrieve for NoRetrieval {
    fn retrieve(
        &self,
        _: &jsonschema::Uri<String>,
    ) -> Result<Json, Box<dyn std::error::Error + Send + Sync>> {
        Err(Box::new(std::io::Error::other(
            "offline schema registry only",
        )))
    }
}

/// Native validation failures contain no submitted schema/instance contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaDiagnosticLocation {
    /// Original raw JCS document digest, never a private rewritten resource URI.
    pub document: Digest,
    /// Schema location within the original document.
    pub pointer: JsonPointer,
}

/// Redacted native schema admission failure with an original canonical location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeSchemaDiagnostic {
    /// Location when the failure belongs to one known schema node/document.
    pub location: Option<SchemaDiagnosticLocation>,
    /// Underlying native schema failure.
    pub error: NativeSchemaError,
}

impl fmt::Display for NativeSchemaDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "schema at {:?}: {}", self.location, self.error)
    }
}

impl std::error::Error for NativeSchemaDiagnostic {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Native validation failures contain no submitted schema/instance contents.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum NativeSchemaError {
    /// A derived ordinary type exceeded its representation limits.
    Type(crate::TypeError),
    /// Private native compilation input exceeds document/aggregate byte ceilings.
    CompilationInputLimit,
    /// JSON input limit/profile failure.
    Json(JsonError),
    /// Schema catalog/reference failure.
    Resources(SchemaResourceError),
    /// Invalid native backend options.
    InvalidOptions,
    /// Invalid schema or unsupported regex syntax/compiled representation.
    InvalidSchema,
    /// Required vocabulary not implemented by this profile.
    UnsupportedVocabulary,
    /// Pattern text exceeds its configured bound.
    PatternLimit,
    /// Callable object-root constraint cannot be established.
    ObjectRootRequired,
    /// Admission traversal exceeds configured work/collection bounds.
    AdmissionLimit,
    /// No validator for the requested retrieval root.
    UnknownRoot,
    /// Backend failure, distinct from ordinary invalid instance data.
    EngineFailure,
}

impl From<JsonError> for NativeSchemaError {
    fn from(e: JsonError) -> Self {
        Self::Json(e)
    }
}

impl From<crate::TypeError> for NativeSchemaError {
    fn from(e: crate::TypeError) -> Self {
        Self::Type(e)
    }
}

impl From<SchemaResourceError> for NativeSchemaError {
    fn from(e: SchemaResourceError) -> Self {
        Self::Resources(e)
    }
}

impl fmt::Display for NativeSchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "native schema validation: {self:?}")
    }
}

impl std::error::Error for NativeSchemaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Json(e) => Some(e),
            Self::Type(e) => Some(e),
            Self::Resources(e) => Some(e),
            _ => None,
        }
    }
}
