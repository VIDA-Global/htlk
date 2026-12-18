use super::*;
use BuiltinType::{Boolean, Float, Integer, Json, Null, String};
use ValueTypeKind::{List, Record, Union};

fn field(name: &str) -> PathStep {
    PathStep::Field(name.into())
}

#[test]
fn declared_fields_stop_at_instance_boundaries_but_include_references_and_conditional_branches() {
    let (catalog, _) = catalog(
        r##"{
        "$id":"https://example.org/root",
        "properties":{"a":{"properties":{"nested":true}}},
        "$defs":{"used":{"properties":{"b":true}},"unused":{"properties":{"hidden":true}}},
        "allOf":[{"$ref":"#/$defs/used"},{"properties":{"a":true}}],
        "anyOf":[{"properties":{"c":true}}],"oneOf":[{"properties":{"d":true}}],
        "if":{"properties":{"predicate":true}},
        "then":{"properties":{"e":true}},"else":{"properties":{"f":true}},
        "dependentSchemas":{"a/~":{"properties":{"g":true}}},
        "x-htlk-private-declared-fields":["forged"]
    }"##,
    );
    let limits = Limits::default();
    let fields = projection::ProjectionAdmission::default()
        .fields(
            &catalog,
            "https://example.org/root",
            &htlk_executable::JsonPointer::new("", &limits).unwrap(),
            &limits,
        )
        .unwrap();
    assert_eq!(fields, ["a", "b", "c", "d", "e", "f", "g"]);
}

#[test]
fn projection_admission_charges_each_root_even_when_declared_names_are_empty() {
    let uri = "https://example.org/root";
    let (catalog, _) =
        catalog(r#"{"$id":"https://example.org/root","properties":{"":true,"π":true}}"#);
    let root = htlk_executable::JsonPointer::new("", &Limits::default()).unwrap();
    // Root pointer, resource location and both field names each occupy one entry.
    let per_root = uri.len() + "π".len() + 4;
    for allowance in [2 * per_root - 1, 2 * per_root] {
        let limits = Limits {
            max_document_bytes: allowance,
            ..Default::default()
        };
        let mut admission = projection::ProjectionAdmission::default();
        let mut admit = || admission.fields(&catalog, uri, &root, &limits);
        assert_eq!(admit().unwrap(), ["", "π"]);
        if allowance == 2 * per_root {
            assert_eq!(admit().unwrap(), ["", "π"]);
        } else {
            assert_eq!(admit(), Err(NativeSchemaError::AdmissionLimit));
        }
    }
}

#[test]
fn projection_depth_exhaustion_proves_neither_presence_nor_scalar_family() {
    let (catalog, _) = catalog(
        r##"{"$id":"https://example.org/items","type":"array","items":{
            "type":"object","required":["ok"],"properties":{"ok":{"$ref":"#/$defs/b"}}
        },"$defs":{"b":{"type":"boolean"}}}"##,
    );
    let path = [PathStep::Index(0), field("ok")];
    for (max_depth, expected, required) in [(3, Json, false), (4, Boolean, true)] {
        let limits = Limits {
            max_depth,
            ..Default::default()
        };
        let (port, _) =
            hints::projection_hint(&catalog, "https://example.org/items", &path, &limits).unwrap();
        assert_eq!(*port.value_type(), ValueType::builtin(expected));
        assert_eq!(port.required(), required);
    }
}

#[test]
fn nested_presence_requires_every_field_and_preserves_array_item_shapes() {
    let (schemas, id) = compile(
        r#"{
        "type":"object","required":["entries"],"properties":{
            "entries":{"type":"array","items":{"type":"object","required":["a/b"],
                "properties":{"a/b":{"type":"boolean"},"~":{"type":"string"}}}},
            "maybe":{"type":"object","required":["value"],"properties":{"value":{"type":"null"}}}
        }}"#,
    );
    let hint = |path: &[PathStep]| {
        schemas
            .projection_hint(&id, path, &Limits::default())
            .unwrap()
            .0
    };
    for (path, required, kind) in [
        (
            vec![field("entries"), PathStep::Index(0), field("a/b")],
            true,
            Boolean,
        ),
        (
            vec![field("entries"), PathStep::Index(0), field("~")],
            false,
            String,
        ),
        (vec![field("maybe"), field("value")], false, Null),
    ] {
        let port = hint(&path);
        assert_eq!(port.required(), required);
        assert_eq!(*port.value_type(), ValueType::builtin(kind));
    }
    let root = hint(&[]);
    let Record(fields) = root.value_type().kind() else {
        panic!()
    };
    for (name, port) in fields {
        assert_eq!(port, &hint(&[field(name)]));
        if name == "entries" {
            let List(item) = port.value_type().kind() else {
                panic!()
            };
            assert_eq!(
                item.as_ref(),
                hint(&[field(name), PathStep::Index(0)]).value_type()
            );
        }
    }
}

#[test]
fn family_walk_excludes_incompatible_containers_and_intersects_reference_constraints() {
    for (schema, path, expected) in [
        (
            r#"{"anyOf":[{"type":"object","properties":{"x":{"type":"null"}}},{"type":"array","properties":{"x":{"type":"string"}}}]}"#,
            field("x"),
            Null,
        ),
        (
            r#"{"anyOf":[{"type":"array","items":{"type":"boolean"}},{"type":"object","items":{"type":"string"}}]}"#,
            PathStep::Index(0),
            Boolean,
        ),
        (
            r#"{"type":"object","additionalProperties":{"type":"string"}}"#,
            field("other"),
            String,
        ),
        (
            r#"{"type":"object","additionalProperties":false}"#,
            field("other"),
            Json,
        ),
    ] {
        let (schemas, id) = compile(schema);
        let (hint, _) = schemas
            .projection_hint(&id, &[path], &Limits::default())
            .unwrap();
        assert_eq!(*hint.value_type(), ValueType::builtin(expected));
    }
    let (schemas, id) = compile(
        r##"{"$defs":{"n":{"type":["integer","null"]}},"$ref":"#/$defs/n","allOf":[{"type":["number","boolean"]}]}"##,
    );
    let (hint, _) = schemas
        .projection_hint(&id, &[], &Limits::default())
        .unwrap();
    let Union(types) = hint.value_type().kind() else {
        panic!()
    };
    assert_eq!(types.len(), 2);
    for kind in [Integer, Float] {
        assert!(types.contains(&ValueType::builtin(kind)));
    }
}
