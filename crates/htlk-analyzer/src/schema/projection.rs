//! Offline preparation of declared-field annotations for schema projections.
use crate::{JsonPointer, NativeSchemaError as N, SchemaCatalog, SchemaResourceError as R};
use htlk_executable::cbor::{Limits, Map, Value};
use std::collections::BTreeSet;
type Pending<'a> = Vec<(&'a str, JsonPointer, &'a Value)>;
struct Source<'a, 'p> {
    uri: &'a str,
    pointer: &'p JsonPointer,
    schema: &'a Map,
}
/// Backend annotation identifying declared fields at the original instance root.
pub const DECLARED_FIELDS: &str = "x-htlk-private-declared-fields";

#[derive(Default)]
pub(crate) struct ProjectionAdmission {
    bytes: usize,
}
impl ProjectionAdmission {
    fn charge(&mut self, bytes: usize, limits: &Limits) -> Result<(), crate::NativeSchemaError> {
        // Include one byte for each derived entry, even when its text is empty.
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .and_then(|n| n.checked_add(1))
            .ok_or(crate::NativeSchemaError::AdmissionLimit)?;
        if self.bytes > limits.max_document_bytes {
            return Err(crate::NativeSchemaError::AdmissionLimit);
        }
        Ok(())
    }
    pub(crate) fn fields(
        &mut self,
        catalog: &SchemaCatalog,
        uri: &str,
        pointer: &JsonPointer,
        limits: &Limits,
    ) -> Result<Vec<String>, crate::NativeSchemaError> {
        let document = catalog.document(uri).ok_or(N::UnknownRoot)?;
        let value = pointer.resolve(document).map_err(R::from)?;
        self.charge(pointer.to_string().len(), limits)?;
        let mut pending = vec![(uri, pointer.clone(), value)];
        let mut visited = BTreeSet::new();
        let mut fields = BTreeSet::new();

        self.visit(catalog, limits, &mut pending, &mut visited, &mut fields)?;
        Ok(fields.into_iter().collect())
    }
    fn visit<'a>(
        &mut self,
        catalog: &'a SchemaCatalog,
        limits: &Limits,
        pending: &mut Pending<'a>,
        visited: &mut BTreeSet<(&'a str, String)>,
        fields: &mut BTreeSet<String>,
    ) -> Result<(), N> {
        while let Some((uri, pointer, value)) = pending.pop() {
            let text = pointer.to_string();
            self.charge(uri.len().saturating_add(text.len()), limits)?;
            if !visited.insert((uri, text)) {
                continue;
            }
            let Value::Map(schema) = value else {
                continue;
            };

            let source = Source {
                uri,
                pointer: &pointer,
                schema,
            };
            self.properties(schema, limits, fields)?;
            self.references(&source, catalog, limits, pending)?;
            self.children(&source, limits, pending)?;
        }
        Ok(())
    }
    fn properties(
        &mut self,
        schema: &Map,
        limits: &Limits,
        fields: &mut BTreeSet<String>,
    ) -> Result<(), N> {
        if let Some(Value::Map(properties)) = schema.get("properties") {
            for (name, _) in properties.iter() {
                self.charge(name.len(), limits)?;
                fields.insert(name.to_owned());
            }
        }
        Ok(())
    }
    fn references<'a>(
        &mut self,
        source: &Source<'a, '_>,
        catalog: &'a SchemaCatalog,
        limits: &Limits,
        pending: &mut Pending<'a>,
    ) -> Result<(), N> {
        let Source {
            uri,
            pointer,
            schema,
        } = *source;
        for keyword in ["$ref", "$dynamicRef"] {
            if let Some(Value::Text(reference)) = schema.get(keyword) {
                self.charge(reference.len(), limits)?;
                let target = catalog.resolve(uri, pointer, reference, limits)?;
                self.charge(target.pointer().to_string().len(), limits)?;
                pending.push((
                    target.retrieval_uri(),
                    target.pointer().clone(),
                    target.value(),
                ));
            }
        }
        Ok(())
    }
    fn children<'a>(
        &mut self,
        source: &Source<'a, '_>,
        limits: &Limits,
        pending: &mut Pending<'a>,
    ) -> Result<(), N> {
        let Source {
            uri,
            pointer,
            schema,
        } = *source;
        for keyword in ["allOf", "anyOf", "oneOf"] {
            if let Some(Value::Array(children)) = schema.get(keyword) {
                let parent = self.child(pointer, keyword, limits)?;
                for (index, value) in children.iter().enumerate() {
                    let child = self.child(&parent, &index.to_string(), limits)?;
                    pending.push((uri, child, value));
                }
            }
        }

        self.branches(source, limits, pending)
    }
    fn branches<'a>(
        &mut self,
        source: &Source<'a, '_>,
        limits: &Limits,
        pending: &mut Pending<'a>,
    ) -> Result<(), N> {
        let Source {
            uri,
            pointer,
            schema,
        } = *source;
        for keyword in ["then", "else"] {
            if let Some(value) = schema.get(keyword) {
                pending.push((uri, self.child(pointer, keyword, limits)?, value));
            }
        }
        if let Some(Value::Map(children)) = schema.get("dependentSchemas") {
            let parent = self.child(pointer, "dependentSchemas", limits)?;
            for (name, value) in children.iter() {
                pending.push((uri, self.child(&parent, name, limits)?, value));
            }
        }
        Ok(())
    }
    fn child(
        &mut self,
        parent: &JsonPointer,
        token: &str,
        limits: &Limits,
    ) -> Result<JsonPointer, N> {
        let parent = parent.to_string();
        let size = token
            .len()
            .checked_mul(2)
            .and_then(|n| n.checked_add(parent.len()))
            .and_then(|n| n.checked_add(1))
            .ok_or(crate::NativeSchemaError::AdmissionLimit)?;
        if size > limits.max_document_bytes {
            return Err(crate::NativeSchemaError::AdmissionLimit);
        }
        self.charge(size, limits)?;
        let escaped = token.replace('~', "~0").replace('/', "~1");
        JsonPointer::new(&format!("{parent}/{escaped}"), limits)
            .map_err(crate::SchemaResourceError::from)
            .map_err(Into::into)
    }
}
