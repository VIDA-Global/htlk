use super::*;
use htlk_executable::{JsonPointer, cbor::Value};
mod merge;
mod revision;

fn sample(reference: &str) -> InferenceSample {
    InferenceSample {
        reference: reference.into(),
        value: JsonDocument::new(br#"{"count":1}"#, &Limits::default()).unwrap(),
        context: InferenceContext {
            server: Digest::from_bytes([1; 32]),
            descriptor: Digest::from_bytes([2; 32]),
            extraction_policy: Digest::from_bytes([3; 32]),
        },
        observation: SampleObservation {
            successful: true,
            complete: true,
            truncated: false,
            uncertain: false,
        },
        sanitized: false,
        excluded_fields: vec![],
    }
}

fn infer(
    samples: &[InferenceSample],
    policy: &InferencePolicy,
) -> Result<InferenceRevision, InferenceError> {
    infer_schema(
        samples,
        sample("origin").context,
        policy,
        &Limits::default(),
    )
}

#[test]
fn source_flags_include_exclusions_without_adding_their_values_to_the_schema() {
    let policy = InferencePolicy::default();
    let accepted = sample("z");
    let baseline = infer(std::slice::from_ref(&accepted), &policy).unwrap();
    let flags = ["errors", "incomplete", "truncated", "uncertain"];
    for (index, reason) in ["observation_class", "incomplete", "truncated", "uncertain"]
        .iter()
        .enumerate()
    {
        let mut excluded = sample("a");
        excluded.value = JsonDocument::new(br#"{"secret":"private"}"#, &Limits::default()).unwrap();
        excluded.observation = SampleObservation {
            successful: index != 0,
            complete: index != 1,
            truncated: index == 2,
            uncertain: index == 3,
        };
        let revision = infer(&[excluded, accepted.clone()], &policy).unwrap();
        assert_eq!(revision.schema(), baseline.schema());
        let Value::Map(root) = revision.evidence().value() else {
            panic!()
        };
        assert_eq!(root.get("sample_count"), Some(&Value::Integer(1)));
        let Some(Value::Array(items)) = root.get("excluded_samples") else {
            panic!()
        };
        let [Value::Map(item)] = items.as_slice() else {
            panic!()
        };
        assert_eq!(
            item.get("excluded_reason"),
            Some(&Value::Text((*reason).into()))
        );
        let Some(Value::Map(saved)) = root.get("source_flags") else {
            panic!()
        };
        for (i, name) in flags.iter().enumerate() {
            assert_eq!(saved.get(name), Some(&Value::Bool(i == index)));
        }
    }
}

#[test]
fn immutable_sample_identity_and_sanitization_are_checked_before_selection() {
    let policy = InferencePolicy::default();
    let source = sample("one");
    let mut other = source.clone();
    other.observation.uncertain = true;
    assert!(matches!(
        infer(&[source.clone(), other.clone()], &policy),
        Err(InferenceError::ConflictingSample)
    ));
    other.context.server = Digest::from_bytes([5; 32]);
    assert!(matches!(
        infer(&[source, other], &policy),
        Err(InferenceError::Context)
    ));
    assert!(matches!(
        infer(&[sample("")], &policy),
        Err(InferenceError::Shape(_))
    ));
    let mut redacted = sample("redacted");
    redacted
        .excluded_fields
        .push(JsonPointer::new("/secret", &Limits::default()).unwrap());
    assert!(matches!(
        infer(std::slice::from_ref(&redacted), &policy),
        Err(InferenceError::Shape(_))
    ));
    redacted.sanitized = true;
    infer(&[redacted], &policy).unwrap();
}

#[test]
fn duplicate_sources_consume_count_and_utf8_byte_limits_before_deduplication() {
    let source = sample("π");
    let mut policy = InferencePolicy::default();
    policy.limits.samples = 2;
    policy.limits.sample_bytes = 2 * (source.value.as_bytes().len() + source.reference.len());
    let samples = [source.clone(), source];
    let exact = infer(&samples, &policy).unwrap();
    assert_eq!(
        exact.evidence(),
        infer(&samples[..1], &policy).unwrap().evidence()
    );
    policy.limits.samples = 1;
    assert!(matches!(
        infer(&samples, &policy),
        Err(InferenceError::Limit {
            resource: "samples",
            selected_samples: 0
        })
    ));
    policy.limits.samples = 2;
    policy.limits.sample_bytes -= 1;
    assert!(matches!(
        infer(&samples, &policy),
        Err(InferenceError::Limit {
            resource: "sample_bytes",
            selected_samples: 0
        })
    ));
}
