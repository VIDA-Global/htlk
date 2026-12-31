use super::super::fixtures::tool;
use super::*;
use crate::execution::{control, step};
mod diagnostics;

const RAW: &[u8] = br#"{"content":[]}"#;

#[actix::test]
async fn evidence_checks_the_authored_path_and_identity_before_classifying_a_non_mcp_node() {
    let (runtime, context, lease, _) = step::tests::waiting_run().await;
    let record = control::all(&runtime, &lease, RecordFamily::Invocation)
        .await
        .unwrap()
        .remove(0);
    let mut view = runtime
        .inspect_node(&context, lease.run_id(), record.key.id.parse().unwrap())
        .await
        .unwrap();
    let document = runtime
        .source_document(view.origin_executable)
        .await
        .unwrap();
    let limits = &runtime.config.limits;
    let classify = |view: &NodeView| {
        binding_for_view(&document, view, limits)
            .err()
            .unwrap()
            .code()
    };
    assert_eq!(classify(&view), FailureCode::Input);
    assert_eq!(
        runtime
            .inspect_mcp_binding(&context, lease.run_id(), record.key.id.parse().unwrap())
            .await
            .unwrap_err()
            .code(),
        FailureCode::Input
    );
    let original = view.canonical_path.clone();
    let path = original.to_string();
    for malformed in [
        format!("{path}/operation"),
        path.replace("/scopes/", "/instances/"),
        path.replace("/nodes/", "/edges/"),
        format!("{}/999", path.rsplit_once('/').unwrap().0),
    ] {
        view.canonical_path = htlk_executable::JsonPointer::new(&malformed, limits).unwrap();
        assert_eq!(classify(&view), FailureCode::Invariant);
    }
    view.canonical_path = original;
    let digest = view.definition_digest;
    view.definition_digest = hash_bytes(b"other");
    assert_eq!(classify(&view), FailureCode::Digest);
    view.definition_digest = digest;
    view.local_id.push_str("_other");
    assert_eq!(classify(&view), FailureCode::Digest);
}

fn evidence(reader: &Inspection<'_>, binding: &McpBinding) -> StoredRecord {
    let observation = Observation {
        identity: (reader.invocation, reader.attempt),
        binding,
        raw_digest: hash_bytes(RAW),
        delivery: McpDelivery::ResponseReceived,
    };
    let failure = ToolNormalizationError::Evaluation(crate::EvaluationError::Limit("test"));
    let payload = observation
        .record_value(
            Err(&failure),
            &SecurityLabels::default(),
            &reader.runtime.config.limits,
        )
        .unwrap();
    StoredRecord {
        key: key(
            RecordFamily::Observation,
            record_id(&reader.attempt.to_string()),
        ),
        revision: 1,
        final_record: true,
        payload,
    }
}

fn reject_substitution(
    reader: &mut Inspection<'_>,
    binding: &McpBinding,
    original: &McpEvidenceView,
) {
    let mut view = original.clone();
    view.raw_digest = Some(hash_bytes(RAW));
    reader.remaining = 4096;
    let mut record = evidence(reader, binding);
    let payload = record.payload.clone();
    for field in [
        "category",
        "invocation_id",
        "attempt_id",
        "canonical_path",
        "failure_code",
        "normalization_digest",
    ] {
        record.payload = replace(
            &payload,
            [(field, Value::Text(hash_bytes(b"other").to_string()))],
        )
        .unwrap();
        assert_eq!(
            reader
                .recorded(&mut view, binding, &record)
                .unwrap_err()
                .code(),
            FailureCode::Digest
        );
    }
    record.payload = payload;
    record.final_record = false;
    assert_eq!(
        reader
            .recorded(&mut view, binding, &record)
            .unwrap_err()
            .code(),
        FailureCode::Digest
    );
    record.final_record = true;
    record.key.id.push('0');
    assert_eq!(
        reader
            .recorded(&mut view, binding, &record)
            .unwrap_err()
            .code(),
        FailureCode::Digest
    );
    assert!(view.recorded_normalization.is_none() && view.failure_code.is_none());
    assert_eq!(reader.remaining, 4096);
}

fn budgets(reader: &mut Inspection<'_>, binding: &McpBinding, original: &McpEvidenceView) {
    let record = evidence(reader, binding);
    let saved = field(&record.payload, "normalization").unwrap();
    let size = cbor::encode(saved, &reader.runtime.config.limits)
        .unwrap()
        .len();
    let payload = object([
        ("raw", Value::Bytes(RAW.to_vec())),
        ("raw_digest", Value::Text(hash_bytes(RAW).to_string())),
    ])
    .unwrap();
    for (extra, fits, left) in [
        (0, false, 0),
        (size - 1, false, size - 1),
        (size, true, 0),
        (size + 5, true, 5),
    ] {
        let mut view = original.clone();
        reader.remaining = RAW.len() + extra;
        assert_eq!(reader.read(&mut view, &payload, None).unwrap(), Some(RAW));
        reader.recorded(&mut view, binding, &record).unwrap();
        assert_eq!(view.raw_response.as_deref(), Some(RAW));
        assert_eq!(view.recorded_normalization.as_ref(), fits.then_some(saved));
        assert_eq!(reader.remaining, left);
        assert!(view.effect_outcome_uncertain && view.failure_code.is_some());
    }
    let mut view = original.clone();
    reader.remaining = 1;
    let damaged = replace(&payload, [("raw", Value::Bytes(vec![RAW[0]]))]).unwrap();
    assert_eq!(
        reader.read(&mut view, &damaged, None).unwrap_err().code(),
        FailureCode::Digest
    );
    assert!(view.raw_response.is_none());
    assert_eq!(
        reader
            .read(&mut view, &Value::Map(cbor::Map::default()), None)
            .unwrap(),
        None
    );
    reader.read(&mut view, &payload, None).unwrap();
    assert_eq!(view.raw_response.as_deref(), Some(&RAW[..1]));
    assert!(view.raw_truncated);
    assert_eq!(view.raw_digest, Some(hash_bytes(RAW)));
}

#[actix::test]
async fn selected_attempt_binds_the_invocation_and_shares_one_original_and_recorded_byte_budget() {
    let (runtime, context, lease, _) = step::tests::waiting_run().await;
    let limits = &runtime.config.limits;
    let node = control::all(&runtime, &lease, RecordFamily::Invocation)
        .await
        .unwrap()
        .remove(0);
    let invocation = node.key.id.parse().unwrap();
    let attempt = AttemptId::new(invocation, 1, limits).unwrap();
    let run = lease.run_id();
    for maximum in [0, limits.max_document_bytes + 1] {
        assert_eq!(
            runtime
                .inspect_mcp_evidence(&context, run, invocation, attempt, maximum)
                .await
                .unwrap_err()
                .code(),
            FailureCode::Input
        );
    }
    let mut reader = Inspection {
        runtime: &runtime,
        context: &context,
        run,
        invocation,
        attempt,
        remaining: 0,
    };
    let mut node = runtime
        .inspect_node(&context, run, invocation)
        .await
        .unwrap();
    assert_eq!(
        reader.selected(&node).unwrap_err().code(),
        FailureCode::Input
    );
    let binding = tool(limits);
    let view = delivery(&reader, &mut node, &binding);
    reject_substitution(&mut reader, &binding, &view);
    budgets(&mut reader, &binding, &view);
    reconstruction(&mut reader, &binding, &view, node.origin_executable).await;
}

fn delivery(reader: &Inspection<'_>, node: &mut NodeView, binding: &McpBinding) -> McpEvidenceView {
    node.attempts.push(AttemptView {
        attempt_id: reader.attempt,
        number: 2,
        validation: None,
        dispatch_state: "response_recorded".into(),
        delivery: Some(McpDelivery::PossiblySent),
        failure_code: None,
        method: "tools/call".into(),
        owner_fence: 1,
        timeout_ms: 500,
        policy_version: None,
        replay_authorized: None,
    });
    assert_eq!(
        reader.selected(node).unwrap_err().code(),
        FailureCode::Digest
    );
    node.attempts[0].number = 1;
    let view = reader.view(node, reader.selected(node).unwrap(), binding);
    assert!(view.effect_outcome_uncertain && !view.response_received);
    node.attempts[0].delivery = Some(McpDelivery::ResponseReceived);
    let view = reader.view(node, reader.selected(node).unwrap(), binding);
    assert!(view.response_received && !view.effect_outcome_uncertain);
    node.attempts[0].failure_code = Some(FailureCode::McpProtocol);
    assert!(
        reader
            .view(node, reader.selected(node).unwrap(), binding)
            .effect_outcome_uncertain
    );
    view
}

async fn reconstruction(
    reader: &mut Inspection<'_>,
    binding: &McpBinding,
    original: &McpEvidenceView,
    origin: Digest,
) {
    let executable = reader.runtime.admitted(origin).await.unwrap();
    let normalize = |bytes: &[u8]| assess(reader.runtime, &executable, binding, bytes).unwrap();
    let expected = normalize(RAW);
    let size = expected.envelope().document().as_bytes().len();
    let mut record = evidence(reader, binding);
    let observation = Observation {
        identity: (reader.invocation, reader.attempt),
        binding,
        raw_digest: hash_bytes(RAW),
        delivery: McpDelivery::ResponseReceived,
    };
    let mut view = original.clone();
    reader.remaining = size;
    view.raw_digest = Some(hash_bytes(RAW));
    // A successful reconstruction cannot clear historical uncertainty.
    reader
        .reconstruct(&mut view, binding, origin, RAW, Some(&record))
        .await
        .unwrap();
    assert!(view.normalized.is_some());
    assert!(view.effect_outcome_uncertain && view.failure_code.is_some());
    let mut clean = original.clone();
    reader
        .reconstruct(&mut clean, binding, origin, RAW, None)
        .await
        .unwrap();
    assert!(clean.normalized.is_some() && !clean.effect_outcome_uncertain);
    reader
        .reconstruct(
            &mut clean,
            binding,
            origin,
            br#"{"content":[],"isError":true}"#,
            None,
        )
        .await
        .unwrap();
    assert!(clean.effect_outcome_uncertain);
    record.payload = observation
        .record_value(
            Ok(&expected),
            &SecurityLabels::default(),
            &reader.runtime.config.limits,
        )
        .unwrap();
    let mut view = original.clone();
    let different = normalize(br#"{"content":[{"type":"text","text":"other"}]}"#);
    assert_eq!(
        reader
            .normalized(&mut view, different, Some(&record))
            .unwrap_err()
            .code(),
        FailureCode::Digest
    );
    assert!(view.normalized.is_none());
    reader.remaining = size - 1;
    reader
        .normalized(&mut view, expected, Some(&record))
        .unwrap();
    assert!(view.normalized_truncated && view.normalized.is_none());
}
