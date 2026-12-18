use super::*;

fn revision() -> (InferencePolicy, InferenceRevision) {
    let policy = InferencePolicy {
        sample_kind: InferenceSampleKind::ToolError,
        limits: InferenceLimits {
            samples: 3,
            ..Default::default()
        },
    };
    let mut first = sample("first");
    first.observation.successful = false;
    first.sanitized = true;
    first
        .excluded_fields
        .push(JsonPointer::new("/secret", &Limits::default()).unwrap());
    let mut last = sample("last");
    last.observation.successful = false;
    let result = infer(&[last, sample("excluded"), first], &policy).unwrap();
    (policy, result)
}

fn read(revision: &InferenceRevision, evidence: &str) -> Result<InferenceRevision, InferenceError> {
    let limits = &Limits::default();
    let document = JsonDocument::new(evidence.as_bytes(), limits).unwrap();
    InferenceRevision::from_documents(revision.schema().clone(), document, limits)
}

#[test]
fn tool_error_evidence_requires_complete_sorted_and_sanitized_samples() {
    let (policy, original) = revision();
    let limits = &Limits::default();
    let document = policy.document(limits).unwrap();
    assert_eq!(
        InferencePolicy::from_document(&document, limits).unwrap(),
        policy
    );
    let json = std::str::from_utf8(original.evidence().as_bytes()).unwrap();
    assert_eq!(read(&original, json).unwrap(), original);
    for (before, after) in [
        (r#""complete":true"#, r#""complete":false"#),
        (
            r#""limit_exhausted":null"#,
            r#""limit_exhausted":"samples""#,
        ),
        (r#""sample_count":2"#, r#""sample_count":3"#),
        (r#""reference":"first""#, r#""reference":"z""#),
        (r#""reference":"first""#, r#""reference":"excluded""#),
        (r#""reference":"first""#, r#""reference":"""#),
        (r#""value_bytes":11"#, r#""value_bytes":0"#),
        (
            r#""excluded_reason":null"#,
            r#""excluded_reason":"incomplete""#,
        ),
        (r#""observation_class""#, r#""uncertain""#),
        (r#""sanitized":true"#, r#""sanitized":false"#),
        (r#""/secret""#, r#""/~2""#),
        (r#""tool_error""#, r#""success""#),
    ] {
        let changed = json.replacen(before, after, 1);
        assert_ne!(changed, json, "{before}");
        assert!(read(&original, &changed).is_err(), "{after}");
    }
}

#[test]
fn an_identified_policy_still_bounds_excluded_samples_and_combined_document_bytes() {
    let (policy, original) = revision();
    let limits = &Limits::default();
    let saved = policy.document(limits).unwrap();
    let json = std::str::from_utf8(original.evidence().as_bytes()).unwrap();
    let apply = |policy: &InferencePolicy| {
        let replacement = policy.document(limits).unwrap();
        let updated = json
            .replace(
                &saved.digest().to_string(),
                &replacement.digest().to_string(),
            )
            .replace(
                std::str::from_utf8(saved.as_bytes()).unwrap(),
                std::str::from_utf8(replacement.as_bytes()).unwrap(),
            );
        read(&original, &updated)
    };
    let mut reduced = policy;
    reduced.limits.samples = 2;
    assert!(matches!(
        apply(&reduced),
        Err(InferenceError::Limit {
            resource: "samples",
            ..
        })
    ));
    reduced.limits.samples = 3;
    reduced.limits.output_bytes = original.evidence().as_bytes().len();
    assert!(matches!(
        apply(&reduced),
        Err(InferenceError::Limit {
            resource: "output_bytes",
            ..
        })
    ));
}
