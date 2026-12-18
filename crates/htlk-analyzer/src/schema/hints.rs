//! Conservative representation-family refinement at original schema locations.
//! These hints do not replace complete native validation or perform schema subtyping.
use crate::{
    BuiltinType as P, JsonPointer, NativeSchemaError as Error, PathStep, Port, SchemaCatalog,
    SchemaResourceError, TypeContext, ValueType as T, ValueTypeKind as K,
};
use htlk_cbor::{Limits, Map, Value};
use htlk_executable::cbor as htlk_cbor;
use std::collections::BTreeSet;
const NULL: u8 = 1;
const BOOL: u8 = 2;
const NUMBER: u8 = 4;
const STRING: u8 = 8;
const ARRAY: u8 = 16;
const OBJECT: u8 = 32;
const ANY: u8 = 63;

pub(crate) fn projection_hint(
    catalog: &SchemaCatalog,
    uri: &str,
    path: &[PathStep],
    limits: &Limits,
) -> Result<(Port, usize), Error> {
    let pointer = JsonPointer::new("", limits).map_err(SchemaResourceError::from)?;
    let mut walker = Walker {
        catalog,
        limits,
        bytes: 0,
        active: BTreeSet::new(),
    };
    let mask = walker.walk(uri, &pointer, path, 0)?;
    if let Some(port) = walker.shape(uri, &pointer, path, 0)? {
        walker.charge_type(port.value_type())?;
        return Ok((port, walker.bytes));
    }

    let ty = family_type(mask, limits)?;
    Ok((Port::new(ty, path.is_empty()), walker.bytes))
}

fn family_type(mask: u8, limits: &Limits) -> Result<T, Error> {
    // An empty present-value family can still describe a legitimately absent
    // optional property (for example properties: {x:false}); preserve its checks.
    if mask == ANY || mask == 0 {
        return Ok(T::builtin(P::Json));
    }
    let mut types = scalar_types(mask);
    if mask & ARRAY != 0 {
        types.push(T::new(
            K::List(Box::new(T::builtin(P::Json))),
            TypeContext::Value,
            limits,
        )?);
    }
    if mask & OBJECT != 0 {
        types.push(T::new(
            K::Map(Box::new(T::builtin(P::Json))),
            TypeContext::Value,
            limits,
        )?);
    }
    let ty = if types.len() == 1 {
        types.pop().expect("one type")
    } else {
        T::new(K::Union(types), TypeContext::Value, limits)?
    };
    Ok(ty)
}

fn scalar_types(mask: u8) -> Vec<T> {
    let mut types = Vec::new();
    for (bit, primitive) in [(NULL, P::Null), (BOOL, P::Boolean), (STRING, P::String)] {
        if mask & bit != 0 {
            types.push(T::builtin(primitive));
        }
    }
    if mask & NUMBER != 0 {
        types.extend([T::builtin(P::Integer), T::builtin(P::Float)]);
    }
    types
}

struct Location<'a> {
    uri: &'a str,
    pointer: &'a JsonPointer,
    schema: &'a Map,
    depth: usize,
}

struct Walker<'a> {
    catalog: &'a SchemaCatalog,
    limits: &'a Limits,
    bytes: usize,
    active: BTreeSet<(String, String, usize)>,
}

impl Walker<'_> {
    // Structural facts from uncomplicated schemas. Applicators/dynamic scopes
    // retain the family walk above and exact runtime checks rather than guessing
    // field declarations or presence across alternative evaluation paths.
    fn shape(
        &mut self,
        uri: &str,
        pointer: &JsonPointer,
        path: &[PathStep],
        depth: usize,
    ) -> Result<Option<Port>, Error> {
        if depth >= self.limits.max_depth {
            return Ok(None);
        }
        let key = (uri.to_owned(), pointer.to_string(), usize::MAX - path.len());
        self.charge(uri.len().saturating_add(key.1.len()))?;
        if !self.active.insert(key.clone()) {
            return Ok(None);
        }
        let result = self.shape_at(uri, pointer, path, depth);
        self.active.remove(&key);
        result
    }

    fn shape_at(
        &mut self,
        uri: &str,
        pointer: &JsonPointer,
        path: &[PathStep],
        depth: usize,
    ) -> Result<Option<Port>, Error> {
        let document = self.catalog.document(uri).ok_or(Error::UnknownRoot)?;
        let Value::Map(schema) = pointer
            .resolve(document)
            .map_err(SchemaResourceError::from)?
        else {
            return Ok(None);
        };
        if [
            "$dynamicRef",
            "allOf",
            "anyOf",
            "oneOf",
            "if",
            "dependentSchemas",
        ]
        .iter()
        .any(|k| schema.get(k).is_some())
        {
            return Ok(None);
        }
        if let Some(Value::Text(reference)) = schema.get("$ref") {
            let target = self.catalog.resolve(uri, pointer, reference, self.limits)?;
            return self.shape(target.retrieval_uri(), target.pointer(), path, depth + 1);
        }

        let location = Location {
            uri,
            pointer,
            schema,
            depth,
        };
        let required = self.required_names(schema)?;
        match path.split_first() {
            Some((step, rest)) => self.step_shape(&location, step, rest, &required),
            None => self.declared_shape(&location, &required),
        }
    }

    fn required_names<'s>(&mut self, schema: &'s Map) -> Result<BTreeSet<&'s str>, Error> {
        let mut required_names = BTreeSet::new();
        if let Some(Value::Array(names)) = schema.get("required") {
            for name in names {
                if let Value::Text(name) = name {
                    self.charge(name.len())?;
                    required_names.insert(name.as_str());
                }
            }
        }
        Ok(required_names)
    }

    fn step_shape(
        &mut self,
        loc: &Location<'_>,
        step: &PathStep,
        rest: &[PathStep],
        required: &BTreeSet<&str>,
    ) -> Result<Option<Port>, Error> {
        let (child, required) = match step {
            PathStep::Field(name) => {
                if !declares(loc.schema, name) {
                    return Ok(None);
                }
                (
                    self.property(loc.pointer, name)?,
                    required.contains(name.as_str()),
                )
            },
            PathStep::Index(index) => {
                let Some(child) = self.item(loc, *index)? else {
                    return Ok(None);
                };
                return self.shape(loc.uri, &child, rest, loc.depth + 1);
            },
        };
        Ok(self
            .shape(loc.uri, &child, rest, loc.depth + 1)?
            .map(|p| Port::new(p.value_type().clone(), required && p.required())))
    }

    fn property(&mut self, pointer: &JsonPointer, name: &str) -> Result<JsonPointer, Error> {
        let parent = self.child(pointer, "properties")?;
        self.child(&parent, name)
    }

    fn item(&mut self, loc: &Location<'_>, index: u64) -> Result<Option<JsonPointer>, Error> {
        if let Some(Value::Array(prefix)) = loc.schema.get("prefixItems")
            && usize::try_from(index).is_ok_and(|i| i < prefix.len())
        {
            let parent = self.child(loc.pointer, "prefixItems")?;
            return self.child(&parent, &index.to_string()).map(Some);
        }
        if loc.schema.get("items").is_some() {
            return self.child(loc.pointer, "items").map(Some);
        }
        Ok(None)
    }

    fn declared_shape(
        &mut self,
        loc: &Location<'_>,
        required: &BTreeSet<&str>,
    ) -> Result<Option<Port>, Error> {
        let schema = loc.schema;
        let Some(Value::Text(kind)) = schema.get("type") else {
            return Ok(None);
        };

        let ty = match kind.as_str() {
            "array" if schema.get("prefixItems").is_some() => return Ok(None),
            "array" => self.array_type(loc)?,
            "object" => self.object_type(loc, required)?,
            name => {
                let mask = named_mask(name);
                if mask == ANY {
                    return Ok(None);
                }
                family_type(mask, self.limits)?
            },
        };
        self.charge_type(&ty)?;
        Ok(Some(Port::new(ty, true)))
    }

    fn charge_type(&mut self, ty: &T) -> Result<(), Error> {
        self.charge(ty.encode(TypeContext::Value, self.limits)?.len())
    }

    fn array_type(&mut self, loc: &Location<'_>) -> Result<T, Error> {
        let Location {
            schema,
            pointer,
            uri,
            depth,
        } = *loc;
        let item = if schema.get("items").is_some() {
            let child = self.child(pointer, "items")?;
            self.shape(uri, &child, &[], depth + 1)?
                .map(|p| p.value_type().clone())
                .unwrap_or_else(|| T::builtin(P::Json))
        } else {
            T::builtin(P::Json)
        };
        T::new(K::List(Box::new(item)), TypeContext::Value, self.limits).map_err(Into::into)
    }

    fn object_type(
        &mut self,
        loc: &Location<'_>,
        required_names: &BTreeSet<&str>,
    ) -> Result<T, Error> {
        let Location {
            schema,
            pointer,
            uri,
            depth,
        } = *loc;
        let mut fields = Vec::new();
        if let Some(Value::Map(properties)) = schema.get("properties") {
            let parent = self.child(pointer, "properties")?;
            for (name, _) in properties.iter() {
                self.charge(name.len())?;
                let child = self.child(&parent, name)?;
                let ty = self
                    .shape(uri, &child, &[], depth + 1)?
                    .map(|p| p.value_type().clone())
                    .unwrap_or_else(|| T::builtin(P::Json));
                let required = required_names.contains(name);
                fields.push((name.to_owned(), Port::new(ty, required)));
            }
        }
        T::new(K::Record(fields), TypeContext::Value, self.limits).map_err(Into::into)
    }

    fn charge(&mut self, bytes: usize) -> Result<(), Error> {
        // Include a one-byte visit marker in the derived byte budget.
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .and_then(|n| n.checked_add(1))
            .ok_or(Error::AdmissionLimit)?;
        if self.bytes > self.limits.max_document_bytes {
            return Err(Error::AdmissionLimit);
        }
        Ok(())
    }

    fn child(&mut self, pointer: &JsonPointer, token: &str) -> Result<JsonPointer, Error> {
        let parent = pointer.to_string();
        let size = parent
            .len()
            .checked_add(token.len().checked_mul(2).ok_or(Error::AdmissionLimit)?)
            .and_then(|n| n.checked_add(1))
            .ok_or(Error::AdmissionLimit)?;
        if size > self.limits.max_document_bytes {
            return Err(Error::AdmissionLimit);
        }
        self.charge(size)?;
        JsonPointer::new(
            &format!("{parent}/{}", token.replace('~', "~0").replace('/', "~1")),
            self.limits,
        )
        .map_err(SchemaResourceError::from)
        .map_err(Into::into)
    }

    fn walk(
        &mut self,
        uri: &str,
        pointer: &JsonPointer,
        path: &[PathStep],
        depth: usize,
    ) -> Result<u8, Error> {
        // A cycle/deeper reference proof is uncertain, not a false assertion.
        // Runtime validation retains the exact original resource context.
        if depth >= self.limits.max_depth {
            return Ok(ANY);
        }
        let text = pointer.to_string();
        self.charge(uri.len().saturating_add(text.len()))?;
        let key = (uri.to_owned(), text, path.len());
        if !self.active.insert(key.clone()) {
            return Ok(ANY);
        }
        let result = self.at(uri, pointer, path, depth);
        self.active.remove(&key);
        result
    }

    #[inline(never)]
    fn at(
        &mut self,
        uri: &str,
        pointer: &JsonPointer,
        path: &[PathStep],
        depth: usize,
    ) -> Result<u8, Error> {
        let document = self.catalog.document(uri).ok_or(Error::UnknownRoot)?;
        let value = pointer
            .resolve(document)
            .map_err(SchemaResourceError::from)?;
        let schema = match value {
            Value::Bool(true) => return Ok(ANY),
            Value::Bool(false) => return Ok(0),
            Value::Map(map) => map,
            _ => return Err(Error::InvalidSchema),
        };

        let loc = Location {
            uri,
            pointer,
            schema,
            depth,
        };
        self.object_mask(&loc, path)
    }

    fn object_mask(&mut self, loc: &Location<'_>, path: &[PathStep]) -> Result<u8, Error> {
        let Location {
            schema,
            uri,
            pointer,
            depth,
        } = *loc;
        let own = self.local_mask(schema)?;
        let mut result = self.projected_mask(loc, path, own)?;
        if let Some(Value::Text(reference)) = schema.get("$ref") {
            self.charge(reference.len())?;
            let target = self.catalog.resolve(uri, pointer, reference, self.limits)?;
            result &= self.walk(target.retrieval_uri(), target.pointer(), path, depth + 1)?;
        }
        // A dynamic reference may rebind. Its initial target cannot establish a
        // universal family constraint, so leave it to native checked validation.

        self.applicators(loc, path, result)
    }

    fn local_mask(&mut self, schema: &Map) -> Result<u8, Error> {
        let mut own = type_mask(schema.get("type"));
        if let Some(value) = schema.get("const") {
            own &= value_mask(value);
        }
        if let Some(Value::Array(values)) = schema.get("enum") {
            let mut allowed = 0;
            for value in values {
                self.charge(0)?;
                allowed |= value_mask(value);
            }
            own &= allowed;
        }
        Ok(own)
    }

    fn projected_mask(
        &mut self,
        loc: &Location<'_>,
        path: &[PathStep],
        own: u8,
    ) -> Result<u8, Error> {
        let Some((step, rest)) = path.split_first() else {
            return Ok(own);
        };
        let child = match step {
            PathStep::Field(name) if own & OBJECT != 0 => self.field_target(loc, name)?,
            PathStep::Index(index) if own & ARRAY != 0 => self.item(loc, *index)?,
            _ => return Ok(0),
        };
        match child {
            Some(child) => self.walk(loc.uri, &child, rest, loc.depth + 1),
            None => Ok(ANY),
        }
    }

    fn field_target(
        &mut self,
        loc: &Location<'_>,
        name: &str,
    ) -> Result<Option<JsonPointer>, Error> {
        self.charge(name.len())?;
        if declares(loc.schema, name) {
            return self.property(loc.pointer, name).map(Some);
        }
        if loc.schema.get("patternProperties").is_some()
            || loc.schema.get("additionalProperties").is_none()
        {
            return Ok(None);
        }
        self.child(loc.pointer, "additionalProperties").map(Some)
    }

    fn applicators(
        &mut self,
        loc: &Location<'_>,
        path: &[PathStep],
        mut result: u8,
    ) -> Result<u8, Error> {
        let Location {
            schema,
            pointer,
            uri,
            depth,
        } = *loc;
        for keyword in ["allOf", "anyOf", "oneOf"] {
            if let Some(Value::Array(children)) = schema.get(keyword) {
                let parent = self.child(pointer, keyword)?;
                let mut combined = if keyword == "allOf" {
                    ANY
                } else {
                    0
                };
                for index in 0..children.len() {
                    let child = self.child(&parent, &index.to_string())?;
                    let mask = self.walk(uri, &child, path, depth + 1)?;
                    if keyword == "allOf" {
                        combined &= mask;
                    } else {
                        combined |= mask;
                    }
                }
                result &= combined;
            }
        }
        Ok(result)
    }
}

fn value_mask(value: &Value) -> u8 {
    match value {
        Value::Null => NULL,
        Value::Bool(_) => BOOL,
        Value::Integer(_) | Value::Float(_) => NUMBER,
        Value::Text(_) => STRING,
        Value::Array(_) => ARRAY,
        Value::Map(_) => OBJECT,
        Value::Bytes(_) => 0,
    }
}

fn declares(schema: &Map, name: &str) -> bool {
    matches!(schema.get("properties"),Some(Value::Map(properties)) if properties.get(name).is_some())
}

fn named_mask(name: &str) -> u8 {
    match name {
        "null" => NULL,
        "boolean" => BOOL,
        "integer" | "number" => NUMBER,
        "string" => STRING,
        "array" => ARRAY,
        "object" => OBJECT,
        _ => ANY,
    }
}

fn type_mask(value: Option<&Value>) -> u8 {
    match value {
        Some(Value::Text(name)) => named_mask(name),
        Some(Value::Array(values)) => values
            .iter()
            .fold(0, |mask, value| mask | type_mask(Some(value))),
        _ => ANY,
    }
}
