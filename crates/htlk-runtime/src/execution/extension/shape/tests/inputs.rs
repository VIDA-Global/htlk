use super::*;
use crate::execution::step::tests::{root_state, waiting_run};

fn inputs(required: bool) -> Scope {
    let port = Port::new(ValueType::builtin(BuiltinType::Json), required);
    definition(ScopeFields {
        inputs: PortTable::new(vec![("request".parse().unwrap(), port)], &Limits::default())
            .unwrap(),
        ..Default::default()
    })
}

#[actix::test]
async fn mounting_must_respect_the_original_principal_and_current_host_ceiling() {
    let (mut runtime, actor, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let usage = runtime
        .store
        .record(lease.run_id(), &key(RecordFamily::Usage, "run"))
        .await
        .unwrap();
    let context = execution_context(&runtime, &usage, &scope.record).unwrap();
    assert_eq!(context.principal(), actor.principal());
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    Arc::get_mut(&mut runtime).unwrap().config.execution_limits =
        ExecutionLimits::new().with_timeout_ms(999).unwrap();
    assert_eq!(
        execution_context(&runtime, &usage, &scope.record)
            .err()
            .unwrap()
            .code(),
        FailureCode::Extension
    );
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        header
    );
}

#[actix::test]
async fn missing_inputs_distinguish_optional_absence_required_failure_and_inherited_null() {
    let (runtime, actor, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let request = ExtensionRequest {
        expected_fingerprint: header.fingerprint,
        composed_fingerprint: header.fingerprint,
        inputs: BTreeMap::new(),
        close_wait: None,
    };
    let command = runtime
        .extension_command(&actor, lease.run_id(), &request, "extend")
        .unwrap();
    let mut attempt = Attempt {
        runtime: &runtime,
        lease: &lease,
        command: &command,
        request: &request,
        header: &header,
        new: &scope.executable,
        root: &scope.definition,
    };
    let previous = attempt.previous(scope.executable.document()).await.unwrap();
    let inherited = previous
        .original
        .entries()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let empty = BTreeMap::new();
    let required = inputs(true);
    attempt.root = &required;
    assert_eq!(
        attempt
            .inputs(&previous, &empty)
            .await
            .err()
            .unwrap()
            .code(),
        FailureCode::Input
    );
    let (manifest, staged) = attempt.inputs(&previous, &inherited).await.unwrap();
    assert_eq!(manifest, previous.original);
    assert!(staged.is_empty());
    let optional = inputs(false);
    attempt.root = &optional;
    let (manifest, staged) = attempt.inputs(&previous, &empty).await.unwrap();
    assert_eq!(manifest.entries().next().unwrap().1, &ManifestEntry::Absent);
    assert!(staged.is_empty());
    assert_ne!(manifest.input_hash(), previous.original.input_hash());
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        header
    );
}

#[actix::test]
async fn explicit_artifact_reuse_preserves_identity_without_creating_a_second_blob() {
    let (runtime, actor, lease, _) = waiting_run().await;
    let scope = root_state(&runtime, &lease).await;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let Value::Bytes(checkpoint) = field(&scope.record.payload, "input_checkpoint").unwrap() else {
        panic!()
    };
    let original = InputManifest::decode(
        checkpoint,
        &scope.definition.fields().inputs,
        &runtime.config.limits,
    )
    .unwrap();
    let (name, ManifestEntry::Value { artifact_id, .. }) = original.entries().next().unwrap()
    else {
        panic!()
    };
    let request = ExtensionRequest {
        expected_fingerprint: header.fingerprint,
        composed_fingerprint: header.fingerprint,
        inputs: BTreeMap::from([(name.clone(), InputValue::Artifact(*artifact_id))]),
        close_wait: None,
    };
    let command = runtime
        .extension_command(&actor, lease.run_id(), &request, "reuse")
        .unwrap();
    let attempt = Attempt {
        runtime: &runtime,
        lease: &lease,
        command: &command,
        request: &request,
        header: &header,
        new: &scope.executable,
        root: &scope.definition,
    };
    let previous = attempt.previous(scope.executable.document()).await.unwrap();
    let (manifest, staged) = attempt.inputs(&previous, &BTreeMap::new()).await.unwrap();
    assert_eq!(manifest, original);
    assert!(staged.is_empty());
    assert_eq!(
        runtime.store.run_header(lease.run_id()).await.unwrap(),
        header
    );
}
