use super::*;

fn json(text: &str) -> JsonDocument {
    JsonDocument::new(text.as_bytes(), &Limits::default()).unwrap()
}

fn revision(values: &[&str]) -> InferenceRevision {
    let mut samples: Vec<_> = values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let mut source = sample(&format!("source-{index}"));
            source.value = json(value);
            source
        })
        .collect();
    let policy = InferencePolicy::default();
    let result = infer(&samples, &policy).unwrap();
    samples.reverse();
    let reversed = infer(&samples, &policy).unwrap();
    assert_eq!(result.evidence(), reversed.evidence());
    assert_eq!(result.schema(), reversed.schema());
    result
}

fn member<'a>(doc: &'a JsonDocument, key: &str) -> &'a Value {
    let Value::Map(root) = doc.value() else {
        panic!("expected object")
    };
    root.get(key).unwrap()
}

#[test]
fn pooled_array_items_widen_numbers_without_losing_individual_observation_counts() {
    let result = revision(&[r#"[{},1,"text",true]"#, "[null,1.5,false,[]]", "[]"]);
    let expected = json(
        r#"{"type":"array","items":{"anyOf":[
        {"type":"null"},{"type":"boolean"},{"type":"number"},{"type":"string"},
        {"type":"array","items":true},
        {"type":"object","additionalProperties":true,"properties":{},"required":[]}
    ]}}"#,
    );
    assert_eq!(result.schema(), &expected);
    let observations = json(
        r#"{
        "":{"present":3,"total":3,"types":{"array":3}},
        "/items":{"present":8,"total":8,"types":{
            "null":1,"boolean":2,"integer":1,"number":1,"string":1,"array":1,"object":1
        }},
        "/items/items":{"present":0,"total":0,"types":{}}
    }"#,
    );
    assert_eq!(
        member(result.evidence(), "observations"),
        observations.value()
    );
}

#[test]
fn revision_comparison_counts_every_schema_member_even_in_unchanged_subtrees() {
    let before = revision(&[r#"{"x":1}"#]);
    let after = revision(&[r#"{"x":false}"#]);
    let limits = Limits::default();
    for other in [&before, &after] {
        let mut policy = InferencePolicy::default();
        // /properties/x/type is three members below the schema root.
        policy.limits.depth = 3;
        before.difference(other, &policy, &limits).unwrap();
        policy.limits.depth = 2;
        assert!(matches!(
            before.difference(other, &policy, &limits),
            Err(InferenceError::Limit {
                resource: "depth",
                ..
            })
        ));
    }
}

#[test]
fn required_fields_use_object_presence_and_revision_differences_escape_keys_once() {
    let before = revision(&[r#"{"a~/":1,"x":null}"#, r#"{"a~/":2}"#]);
    let expected = json(
        r#"{"type":"object","additionalProperties":true,
        "properties":{"a~/":{"type":"integer"},"x":{"type":"null"}},"required":["a~/"]}"#,
    );
    assert_eq!(before.schema(), &expected);
    let observations = json(
        r#"{
        "":{"present":2,"total":2,"types":{"object":2}},
        "/properties/a~0~1":{"present":2,"total":2,"types":{"integer":2}},
        "/properties/x":{"present":1,"total":2,"types":{"null":1}}
    }"#,
    );
    assert_eq!(
        member(before.evidence(), "observations"),
        observations.value()
    );
    let after = revision(&[r#"{"a~/":1.25,"y":true}"#]);
    let paths = json(r#"["/properties/a~0~1/type","/properties/x","/properties/y","/required"]"#);
    for (a, b) in [(&before, &after), (&after, &before), (&before, &before)] {
        let diff = a
            .difference(b, &InferencePolicy::default(), &Limits::default())
            .unwrap();
        assert_eq!(
            member(&diff, "before"),
            &Value::Text(a.schema().digest().to_string())
        );
        assert_eq!(
            member(&diff, "after"),
            &Value::Text(b.schema().digest().to_string())
        );
        let empty = json("[]");
        let expected = if a.schema() == b.schema() {
            &empty
        } else {
            &paths
        };
        assert_eq!(member(&diff, "changed_paths"), expected.value());
    }
}
