use super::*;
use crate::{
    artifact::{ArtifactInput, PreparedArtifact},
    identity::{RunId, ValueDigest},
    records::SecurityLabels,
};
use htlk_executable::{BuiltinType, ValueType};

fn proposal(
    executable: &Executable,
    producer: ArtifactProducer,
    ty: BuiltinType,
    protected: bool,
) -> StoredRecord {
    let limits = Limits::default();
    let labels = if protected {
        SecurityLabels::new(vec!["restricted".into()], &limits).unwrap()
    } else {
        SecurityLabels::default()
    };
    let artifact = PreparedArtifact::new(
        executable,
        ArtifactInput {
            producer,
            value_type: &ValueType::builtin(ty),
            value: &Value::Bool(true),
            input_artifact_ids: vec![],
            security_labels: labels,
            accepted_at: 1000,
        },
        &limits,
    )
    .unwrap();
    StoredRecord {
        key: crate::store::RecordKey {
            family: RecordFamily::Artifact,
            id: artifact.metadata().artifact_id().to_string(),
        },
        revision: 1,
        final_record: true,
        payload: artifact.metadata().to_value(&limits).unwrap(),
    }
}

#[actix::test]
async fn valid_artifact_hashes_do_not_substitute_for_run_port_and_invocation_authority() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let mut recovery = Recovery::load(&runtime, &lease, header.fence, header.root_scope)
        .await
        .unwrap();
    recovery.validate_origins().await.unwrap();
    recovery.producers().await.unwrap();
    let executable = &recovery.definitions[&header.root_scope].0;
    let input = |run_id, port: &str, ty| {
        proposal(
            executable,
            ArtifactProducer::RunInput {
                run_id,
                extension_number: 0,
                port: port.parse().unwrap(),
            },
            ty,
            false,
        )
    };
    let run = lease.run_id();
    let mut correct = input(run.clone(), "request", BuiltinType::Json);
    recovery.check_producer(&correct).unwrap();
    correct.final_record = false;
    assert_eq!(
        recovery.check_producer(&correct).unwrap_err().code(),
        FailureCode::Digest
    );
    correct.final_record = true;
    correct.key.id = "different".into();
    let node = InvocationId::new(
        header.root_scope,
        &"review".parse().unwrap(),
        &runtime.config.limits,
    )
    .unwrap();
    let output = proposal(
        executable,
        ArtifactProducer::NodeOutput {
            invocation_id: node,
            port: "value".parse().unwrap(),
        },
        BuiltinType::Boolean,
        true,
    );
    for altered in [
        correct,
        output,
        input(
            RunId::new("other".into(), &runtime.config.limits).unwrap(),
            "request",
            BuiltinType::Json,
        ),
        input(run.clone(), "missing", BuiltinType::Json),
        input(run.clone(), "request", BuiltinType::Boolean),
    ] {
        assert_eq!(
            recovery.check_producer(&altered).unwrap_err().code(),
            FailureCode::Digest
        );
    }
    validate(&runtime, &lease).await.unwrap();
}

#[actix::test]
async fn altered_frozen_digest_or_protection_never_adds_a_retention_root() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let executable = runtime.admitted(header.fingerprint).await.unwrap();
    let limits = &runtime.config.limits;
    let doc = executable.document().fields();
    let ports = &doc.scopes[&doc.root_scope].fields().inputs;
    let mut scope = control::all(&runtime, &lease, RecordFamily::Scope)
        .await
        .unwrap()
        .remove(0);
    let checkpoint = decode(&scope, ports, limits).unwrap();
    let (name, entry) = checkpoint.entries().next().unwrap();
    let ManifestEntry::Value {
        artifact_id,
        content_digest,
        security_labels,
    } = entry
    else {
        panic!()
    };
    let other = ValueDigest::new(
        &ValueType::builtin(BuiltinType::Json),
        &Value::Bool(true),
        limits,
    )
    .unwrap();
    let mut roots = BTreeSet::new();
    for (digest, labels) in [
        (other, security_labels.clone()),
        (
            *content_digest,
            SecurityLabels::new(vec!["altered".into()], limits).unwrap(),
        ),
    ] {
        let altered = ManifestEntry::Value {
            artifact_id: *artifact_id,
            content_digest: digest,
            security_labels: labels,
        };
        assert_eq!(
            check_entry(&runtime, &executable, ports, name, &altered, &mut roots)
                .await
                .unwrap_err()
                .code(),
            FailureCode::Digest
        );
        assert!(roots.is_empty());
    }
    scope.payload = replace(&scope.payload, [("input_checkpoint", Value::Null)]).unwrap();
    assert!(decode(&scope, ports, limits).is_err());
    check_entry(&runtime, &executable, ports, name, entry, &mut roots)
        .await
        .unwrap();
    assert_eq!(roots, BTreeSet::from([*artifact_id]));
}

#[actix::test]
async fn retained_definition_digests_obey_the_lease_budget_and_codec_limits() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let mut memo = VerifiedInputs::default();
    let limits = &runtime.config.limits;
    memo.resume(lease.clone(), 32, validate(&runtime, &lease))
        .await
        .unwrap();
    assert!(!memo.nodes.digests.is_empty());
    let count = memo.nodes.digests.len();
    let mut isolated = VerifiedInputs {
        lease: Some(lease.clone()),
        nodes: DefinitionsMemo {
            bounds: memo.nodes.bounds,
            digests: memo.nodes.digests.clone(),
        },
        ..Default::default()
    };
    isolated
        .resume(lease.clone(), count, async {
            let nodes = take_nodes(limits);
            assert_eq!(nodes.len(), count);
            remember_nodes(limits, nodes);
        })
        .await;
    isolated
        .resume(lease.clone(), count - 1, async {
            assert!(take_nodes(limits).is_empty());
        })
        .await;
    memo.resume(lease.clone(), 32, async {
        let smaller = Limits {
            max_depth: 1,
            ..limits.clone()
        };
        assert!(take_nodes(&smaller).is_empty());
    })
    .await;
    memo.resume(lease.clone(), 32, validate(&runtime, &lease))
        .await
        .unwrap();
    assert!(!memo.nodes.digests.is_empty());
    memo.resume(lease.clone(), 0, async {
        assert!(take_nodes(limits).is_empty());
        validate(&runtime, &lease).await.unwrap();
    })
    .await;
    assert!(memo.nodes.digests.is_empty());
}

#[actix::test]
async fn warm_input_check_revalidates_metadata_and_forgets_on_handoff() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let mut memo = VerifiedInputs::default();
    memo.resume(lease.clone(), 32, validate(&runtime, &lease))
        .await
        .unwrap();
    assert!(!memo.entries.is_empty());
    assert!(!memo.nodes.digests.is_empty());
    assert!(!memo.manifests.entries.is_empty());
    assert!(memo.values.verified_count() > 0);
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    memo.resume(lease.clone(), 32, async {
        let mut recovery = Recovery::load(&runtime, &lease, header.fence, header.root_scope)
            .await
            .unwrap();
        let ids = recovery.validate_origins().await.unwrap();
        let checked = expected();
        assert!(!checked.is_empty());
        assert!(checked.keys().all(|id| ids.contains(id)));
    })
    .await;
    // A stale memo cannot vouch for changed metadata. Fail closed at the
    // same authority boundary as a cold recovery, before applying any reply.
    for digest in memo.entries.values_mut() {
        *digest = Digest::from_bytes([0; 32]);
    }
    assert!(matches!(
        memo.resume(lease.clone(), 32, validate(&runtime, &lease))
            .await,
        Err(RuntimeError::Storage(StoreError::Corrupt))
    ));
    // Use the original store to issue a different authority generation.
    let renewed = runtime
        .store
        .acquire(lease.run_id(), "new-owner".to_string(), 11000, 12000)
        .await
        .unwrap();
    assert_ne!(lease.fence(), renewed.fence());
    memo.resume(renewed, 32, async {
        CHECKS.with(|state| assert!(state.borrow().entries.is_empty()));
        CHECKS.with(|state| assert!(state.borrow().nodes.digests.is_empty()));
        CHECKS.with(|state| assert!(state.borrow().manifests.entries.is_empty()));
        CHECKS.with(|state| {
            assert_eq!(
                state.borrow().values,
                crate::store::RecoveryChecks::default()
            )
        });
    })
    .await;
}

#[actix::test]
async fn cached_manifest_rejects_each_altered_field_and_rechecks_dependency_roots() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let executable = runtime.admitted(header.fingerprint).await.unwrap();
    let doc = executable.document().fields();
    let ports = &doc.scopes[&doc.root_scope].fields().inputs;
    let scope = control::all(&runtime, &lease, RecordFamily::Scope)
        .await
        .unwrap()
        .remove(0);
    let mut memo = VerifiedInputs::default();
    memo.resume(lease, 8, async {
        let mut roots = BTreeSet::new();
        manifest(&runtime, &executable, &scope, ports, &mut roots)
            .await
            .unwrap();
        assert!(!roots.is_empty());
        let mut warm = BTreeSet::new();
        manifest(&runtime, &executable, &scope, ports, &mut warm)
            .await
            .unwrap();
        assert_eq!(roots, warm);
        assert_eq!(expected().into_keys().collect::<BTreeSet<_>>(), roots);
        for (key, v) in [
            ("input_hash", Value::Text("wrong".into())),
            ("inputs", Value::Null),
            ("input_checkpoint", Value::Bytes(vec![])),
            ("input_checkpoint", Value::Null),
        ] {
            let mut changed = scope.clone();
            changed.payload = replace(&changed.payload, [(key, v)]).unwrap();
            let mut rejected = BTreeSet::new();
            assert!(
                manifest(&runtime, &executable, &changed, ports, &mut rejected)
                    .await
                    .is_err()
            );
            assert!(rejected.is_empty());
        }
    })
    .await;
}

#[actix::test]
async fn manifest_reuse_needs_all_dependencies_and_obeys_a_reduced_allowance() {
    let (runtime, _, lease, _) = step::tests::waiting_run().await;
    let header = runtime.store.run_header(lease.run_id()).await.unwrap();
    let executable = runtime.admitted(header.fingerprint).await.unwrap();
    let doc = executable.document().fields();
    let ports = &doc.scopes[&doc.root_scope].fields().inputs;
    let scope = control::all(&runtime, &lease, RecordFamily::Scope)
        .await
        .unwrap()
        .remove(0);
    let mut memo = VerifiedInputs::default();
    let mut roots = BTreeSet::new();
    memo.resume(
        lease.clone(),
        1,
        manifest(&runtime, &executable, &scope, ports, &mut roots),
    )
    .await
    .unwrap();
    assert_eq!(roots.len(), 1);
    let (&key, &digest) = memo.entries.first_key_value().unwrap();
    let manifest_id = *memo.manifests.entries.first_key_value().unwrap().0;
    check_manifest_budgets(&lease, manifest_id, key, digest).await;
    // Dropping a typed check forces cold verification even when the manifest
    // itself is still present. The same root must be discovered again.
    memo.entries.clear();
    let mut recovered = BTreeSet::new();
    memo.resume(
        lease.clone(),
        1,
        manifest(&runtime, &executable, &scope, ports, &mut recovered),
    )
    .await
    .unwrap();
    assert_eq!(roots, recovered);
    assert_eq!(memo.entries[&key], digest);
    memo.resume(lease.clone(), 2, async {
        CHECKS.with(|s| {
            s.borrow_mut()
                .required
                .insert(key.0, Digest::from_bytes([0; 32]));
        });
        assert!(!reuse(&key));
        assert_ne!(expected()[&key.0], digest);
        remember_manifest(manifest_id, vec![key]);
        CHECKS.with(|s| assert_eq!(s.borrow().manifests.keys, 1));
    })
    .await;
    memo.entries.clear();
    memo.resume(lease, 0, async {
        CHECKS.with(|s| assert!(s.borrow().manifests.entries.is_empty()));
        let mut cold = BTreeSet::new();
        manifest(&runtime, &executable, &scope, ports, &mut cold)
            .await
            .unwrap();
        assert_eq!(cold, roots);
    })
    .await;
    assert!(memo.entries.is_empty());
}

async fn check_manifest_budgets(lease: &RunLease, manifest: ManifestKey, key: Key, digest: Digest) {
    let mut other = manifest;
    other.4 = Some(hash_bytes(b"another checkpoint"));
    let mut memo = VerifiedInputs {
        lease: Some(lease.clone()),
        entries: BTreeMap::from([(key, digest)]),
        ..Default::default()
    };
    memo.resume(lease.clone(), 1, async {
        assert!(reuse(&key));
        remember_manifest(manifest, vec![key]);
        remember_manifest(other, vec![]);
    })
    .await;
    assert_eq!(memo.manifests.entries.len(), 1);
    memo.resume(lease.clone(), 1, async {
        assert!(reuse(&key));
        assert_eq!(expected().get(&key.0), Some(&digest));
    })
    .await;
    // Two ports can depend on the same checked input. Budget the links
    // separately even though only a single typed check is retained.
    memo.manifests = Manifests::default();
    memo.resume(lease.clone(), 2, async {
        remember_manifest(manifest, vec![key, key]);
        remember_manifest(other, vec![key]);
    })
    .await;
    assert_eq!(memo.manifests.entries.len(), 1);
    memo.resume(lease.clone(), 1, async {
        assert!(!reuse(&key));
    })
    .await;
    assert!(memo.manifests.entries.is_empty());
    memo.resume(lease.clone(), 2, async {
        remember_manifest(manifest, vec![]);
        remember_manifest(other, vec![]);
    })
    .await;
    assert_eq!(memo.manifests.entries.len(), 2);
    memo.resume(lease.clone(), 1, async {}).await;
    assert!(memo.manifests.entries.is_empty());
    memo.entries.insert(key, digest);
    memo.resume(lease.clone(), 0, async {
        assert!(!reuse(&key));
    })
    .await;
}
