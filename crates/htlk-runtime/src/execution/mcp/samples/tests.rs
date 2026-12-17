use super::*;
use crate::execution::mcp::evidence;
use crate::{
    artifact::{ArtifactInput, PreparedArtifact},
    execution::{AttemptView, NodeView, step},
    identity::AttemptId,
};
use htlk_executable::{ValueType, digest::hash_bytes};

#[actix::test]
async fn selection_limits_precede_source_access_and_exact_fit_still_checks_the_producer() {
    let (runtime, context, lease, _) = step::tests::waiting_run().await;
    let (selection, _) = source(&runtime, &context, &lease).await;
    let exact = selection.run_id.as_str().len() + selection.invocation_id.to_string().len();
    let mut policy = InferencePolicy::default();
    policy.limits.samples = 1;
    let infer = async |sources: &[McpInferenceSelection], policy: &InferencePolicy| {
        runtime
            .infer_mcp_results(&context, sources, policy)
            .await
            .unwrap_err()
    };
    let two = [selection.clone(), selection.clone()];
    assert_eq!(infer(&two, &policy).await.code(), FailureCode::Budget);
    let one = std::slice::from_ref(&selection);
    policy.limits.sample_bytes = exact - 1;
    assert_eq!(infer(one, &policy).await.code(), FailureCode::Budget);
    policy.limits.sample_bytes = exact;
    let error = infer(one, &policy).await;
    assert!(matches!(error, RuntimeError::Failure(_)), "{error:?}");
    assert_eq!(error.code(), FailureCode::Input);
}

#[test]
fn selected_null_is_a_sample_but_unselected_or_exhausted_extraction_is_not() {
    let envelope = |status: &str| {
        object([
            (
                "extraction",
                object([("status", Value::Text(status.into()))]).unwrap(),
            ),
            ("data", Value::Null),
        ])
        .unwrap()
    };
    for (status, code) in [
        ("exhausted", FailureCode::Budget),
        ("ambiguous", FailureCode::OutputMissing),
    ] {
        assert_eq!(selected_data(&envelope(status)).unwrap_err().code(), code);
    }
    let selected = envelope("selected");
    let data = selected_data(&selected).unwrap();
    assert_eq!(data, &Value::Null);
    let mut policy = InferencePolicy::default();
    policy.limits.sample_bytes = 12;
    let mut used = 0;
    for index in 0..2 {
        let sample =
            bounded_sample(data, "π", &mut used, &policy, &Limits::default(), index).unwrap();
        assert_eq!(sample.as_bytes(), b"null");
    }
    assert_eq!(used, 12);
}

async fn source(
    runtime: &std::sync::Arc<Runtime>,
    context: &HostContext,
    lease: &crate::store::RunLease,
) -> (McpInferenceSelection, NodeView) {
    let scope = step::tests::root_state(runtime, lease).await;
    let invocation_id = scope.nodes[&"review".parse::<crate::Identifier>().unwrap()]
        .key
        .id
        .parse()
        .unwrap();
    let selection = McpInferenceSelection {
        run_id: lease.run_id().clone(),
        invocation_id,
    };
    let view = runtime
        .inspect_node(context, lease.run_id(), invocation_id)
        .await
        .unwrap();
    (selection, view)
}

#[actix::test]
async fn accepted_artifact_identity_cannot_replace_the_selected_output_authority() {
    let (runtime, context, lease, _) = step::tests::waiting_run().await;
    let (selection, mut view) = source(&runtime, &context, &lease).await;
    let executable = runtime.admitted(view.origin_executable).await.unwrap();
    let limits = &runtime.config.limits;
    let binding = evidence::fixtures::tool(limits);
    let raw = br#"{"content":[],"structuredContent":{"n":1}}"#;
    let result = evidence::assess(&runtime, &executable, &binding, raw).unwrap();
    let node = |invocation_id, port: &str| ArtifactProducer::NodeOutput {
        invocation_id,
        port: port.parse().unwrap(),
    };
    let prepare = |producer, ty| {
        PreparedArtifact::new(
            &executable,
            ArtifactInput {
                producer,
                value_type: &ValueType::builtin(ty),
                value: if ty == BuiltinType::Json {
                    &Value::Bool(true)
                } else {
                    result.envelope().value()
                },
                input_artifact_ids: vec![],
                security_labels: Default::default(),
                accepted_at: 1000,
            },
            limits,
        )
        .unwrap()
    };
    let id = selection.invocation_id;
    let other =
        InvocationId::new(view.scope_instance_id, &"other".parse().unwrap(), limits).unwrap();
    let tool = BuiltinType::McpToolResult;
    for (producer, ty) in [
        (node(other, "value"), tool),
        (node(id, "other"), tool),
        (node(id, "value"), BuiltinType::Json),
        (
            ArtifactProducer::RunInput {
                run_id: selection.run_id.clone(),
                extension_number: 0,
                port: "value".parse().unwrap(),
            },
            tool,
        ),
    ] {
        let artifact = prepare(producer, ty);
        assert_eq!(
            check_producer(artifact.metadata(), &selection, &view)
                .unwrap_err()
                .code(),
            FailureCode::Digest
        );
    }
    let artifact = prepare(node(id, "value"), tool);
    check_producer(artifact.metadata(), &selection, &view).unwrap();
    view.origin_executable = hash_bytes(b"other");
    assert_eq!(
        check_producer(artifact.metadata(), &selection, &view)
            .unwrap_err()
            .code(),
        FailureCode::Digest
    );
}

fn sample() -> InferenceSample {
    InferenceSample {
        reference: "response:saved".into(),
        value: JsonDocument::new(br#"{"n":1}"#, &Limits::default()).unwrap(),
        context: InferenceContext {
            server: hash_bytes(b"server"),
            descriptor: hash_bytes(b"descriptor"),
            extraction_policy: hash_bytes(b"policy"),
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

#[actix::test]
async fn complete_samples_preserve_uncertainty_from_prior_attempts_and_source_protection() {
    let (runtime, context, lease, _) = step::tests::waiting_run().await;
    let (selection, mut view) = source(&runtime, &context, &lease).await;
    let limits = &runtime.config.limits;
    let labels = SecurityLabels::new(vec!["private".into()], limits).unwrap();
    let policy = InferencePolicy::default();
    for number in 1..=2 {
        view.attempts.push(AttemptView {
            number,
            attempt_id: AttemptId::new(selection.invocation_id, number, limits).unwrap(),
            dispatch_state: "response_recorded".into(),
            delivery: Some(McpDelivery::ResponseReceived),
            failure_code: None,
            method: "tools/call".into(),
            timeout_ms: 10,
            owner_fence: 1,
            validation: None,
            policy_version: None,
            replay_authorized: None,
        });
    }
    for (state, delivery, failure, expected) in [
        ("possibly_sent", None, None, true),
        (
            "response_recorded",
            Some(McpDelivery::PossiblySent),
            None,
            true,
        ),
        (
            "response_recorded",
            Some(McpDelivery::NotSent),
            Some(FailureCode::McpTimeout),
            false,
        ),
        (
            "response_recorded",
            Some(McpDelivery::ResponseReceived),
            Some(FailureCode::McpProtocol),
            true,
        ),
    ] {
        let first = &mut view.attempts[0];
        first.dispatch_state = state.into();
        first.delivery = delivery;
        first.failure_code = failure;
        let data = sample();
        let batch = Batch {
            runtime: &runtime,
            context: &context,
            policy: &policy,
            expected: Some(data.context),
            samples: vec![data],
            protection: labels.clone(),
            uncertain_effect: uncertain(&view),
            bytes: 0,
        };
        let sources = std::slice::from_ref(&selection);
        let protected = batch.finish(sources).unwrap();
        assert_eq!(protected.effect_outcome_uncertain(), expected);
        assert_eq!(protected.sources(), sources);
        assert_eq!(protected.labels(), &labels);
        check_summary(&protected);
    }
}

fn check_summary(protected: &ProtectedInferenceRevision) {
    let summary = format!("{protected:?}");
    assert!(summary.contains("source_count: 1") && !summary.contains("private"));
    assert!(summary.contains(&protected.revision().evidence().digest().to_string()));
}
