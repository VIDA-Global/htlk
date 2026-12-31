//! Check frozen input bytes, protection and producer port declarations.
use super::*;
use htlk_executable::{TypeContext, ValueType, cbor, digest::hash_bytes};
use std::cell::RefCell;
#[cfg(all(test, feature = "sqlite"))]
mod tests;

// The only reusable fact is a successful type check on exact bytes. A hit
// must still match the current frozen input and the accepted metadata inside
// the fenced transaction which re-reads, hashes and checks every retained blob.
type Key = (ArtifactId, Digest, Digest, Digest, Digest);

// Hash the three fields consumed by decode() independently. The admitted
// executable and canonical port table bind all entry types and schemas.
type ManifestKey = (Digest, Digest, Digest, Digest, Option<Digest>);

#[derive(Default)]
struct Manifests {
    entries: BTreeMap<ManifestKey, Vec<Key>>,
    keys: usize,
}

// Only admitted static definitions can populate this set. The current
// checkpoint, including its claimed origin, is still checked on every wake.
#[derive(Default)]
struct DefinitionsMemo {
    bounds: Option<(usize, usize)>,
    digests: origins::NodeDigests,
}

#[derive(Default)]
pub(in crate::execution) struct VerifiedInputs {
    lease: Option<RunLease>,
    nodes: DefinitionsMemo,
    entries: BTreeMap<Key, Digest>,
    manifests: Manifests,
    values: crate::store::RecoveryChecks,
}

#[derive(Default)]
struct Checks {
    capacity: usize,
    nodes: DefinitionsMemo,
    entries: BTreeMap<Key, Digest>,
    required: BTreeMap<ArtifactId, Digest>,
    manifests: Manifests,
    values: crate::store::RecoveryChecks,
}

tokio::task_local! { static CHECKS: RefCell<Checks>; }

impl VerifiedInputs {
    pub(in crate::execution) async fn resume<F: Future>(
        &mut self,
        lease: RunLease,
        capacity: usize,
        work: F,
    ) -> F::Output {
        if self.lease.as_ref() != Some(&lease)
            || self.nodes.digests.len() > capacity
            || self.entries.len() > capacity
            || self.manifests.entries.len() > capacity
            || self.manifests.keys > capacity
        {
            *self = Self::default();
        }
        self.lease = Some(lease);
        let state = Checks {
            capacity: capacity.min(2048),
            nodes: std::mem::take(&mut self.nodes),
            entries: std::mem::take(&mut self.entries),
            manifests: std::mem::take(&mut self.manifests),
            values: std::mem::take(&mut self.values),
            required: Default::default(),
        };
        let mut scoped = std::pin::pin!(CHECKS.scope(RefCell::new(state), work));
        let output = scoped.as_mut().await;
        if let Some(checks) = scoped.as_mut().take_value() {
            let checks = checks.into_inner();
            self.nodes = checks.nodes;
            self.entries = checks.entries;
            self.manifests = checks.manifests;
            self.values = checks.values;
        }
        output
    }
}

pub(super) fn take_nodes(limits: &Limits) -> origins::NodeDigests {
    CHECKS
        .try_with(|state| {
            let saved = std::mem::take(&mut state.borrow_mut().nodes);
            if saved.bounds == Some((limits.max_document_bytes, limits.max_depth)) {
                saved.digests
            } else {
                Default::default()
            }
        })
        .unwrap_or_default()
}

pub(super) fn remember_nodes(limits: &Limits, mut digests: origins::NodeDigests) {
    let _ = CHECKS.try_with(|state| {
        let mut state = state.borrow_mut();
        // Local identifiers have no lexical size limit.
        digests.retain(|(_, _, id), _| id.as_str().len() <= 128);
        if digests.len() <= state.capacity {
            state.nodes = DefinitionsMemo {
                bounds: Some((limits.max_document_bytes, limits.max_depth)),
                digests,
            };
        }
    });
}

pub(super) fn begin() -> crate::store::RecoveryChecks {
    let required = expected();
    CHECKS
        .try_with(|state| {
            let mut state = state.borrow_mut();
            let mut values = std::mem::take(&mut state.values);
            values.capacity = state.capacity;
            values.required = required;
            values
        })
        .unwrap_or_default()
}

pub(super) fn confirmed(values: crate::store::RecoveryChecks) {
    let _ = CHECKS.try_with(|state| state.borrow_mut().values = values);
}

pub(super) fn expected() -> BTreeMap<ArtifactId, Digest> {
    CHECKS
        .try_with(|state| std::mem::take(&mut state.borrow_mut().required))
        .unwrap_or_default()
}

fn typed_key(
    artifact: ArtifactId,
    content: Digest,
    labels: &crate::records::SecurityLabels,
    profile: Digest,
    ty: &ValueType,
    limits: &Limits,
) -> Option<Key> {
    if !CHECKS
        .try_with(|state| state.borrow().capacity > 0)
        .unwrap_or(false)
    {
        return None;
    }
    let ty = ty.to_value(TypeContext::Value, limits).ok()?;
    let labels = labels.to_value(limits).ok()?;
    Some((
        artifact,
        content,
        profile,
        hash_bytes(&cbor::encode(&ty, limits).ok()?),
        hash_bytes(&cbor::encode(&labels, limits).ok()?),
    ))
}

fn reuse(key: &Key) -> bool {
    CHECKS.with(|state| {
        let mut state = state.borrow_mut();
        let Some(&metadata) = state.entries.get(key) else {
            return false;
        };
        if state
            .required
            .get(&key.0)
            .is_some_and(|prior| *prior != metadata)
        {
            return false;
        }
        state.required.insert(key.0, metadata);
        true
    })
}

fn manifest_key(
    executable: &Executable,
    record: &StoredRecord,
    ports: &PortTable,
    limits: &Limits,
) -> Option<ManifestKey> {
    if !CHECKS
        .try_with(|s| s.borrow().capacity > 0)
        .unwrap_or(false)
    {
        return None;
    }
    let hash = |v: &Value| cbor::encode(v, limits).ok().map(|b| hash_bytes(&b));
    let fields = map(&record.payload).ok()?;
    let Value::Bytes(bytes) = fields.get("input_checkpoint")? else {
        return None;
    };
    Some((
        executable.fingerprint(),
        hash(&ports.to_value(limits).ok()?)?,
        hash_bytes(bytes),
        hash(fields.get("inputs")?)?,
        optional_hash(fields.get("input_hash"), hash)?,
    ))
}

fn optional_hash(
    value: Option<&Value>,
    hash: impl FnOnce(&Value) -> Option<Digest>,
) -> Option<Option<Digest>> {
    match value {
        Some(v) => hash(v).map(Some),
        None => Some(None),
    }
}

pub(super) async fn manifest(
    runtime: &Runtime,
    executable: &Executable,
    record: &StoredRecord,
    ports: &PortTable,
    ids: &mut BTreeSet<ArtifactId>,
) -> Result<(), RuntimeError> {
    let key = manifest_key(executable, record, ports, &runtime.config.limits);
    if let Some(keys) =
        key.and_then(|k| CHECKS.with(|s| s.borrow().manifests.entries.get(&k).cloned()))
        && keys.iter().all(reuse)
    {
        ids.extend(keys.iter().map(|k| k.0));
        return Ok(());
    }
    let checkpoint = decode(record, ports, &runtime.config.limits)?;
    let mut dependencies = Vec::new();
    let mut complete = key.is_some();
    for (name, entry) in checkpoint.entries() {
        let dependency = check_entry(runtime, executable, ports, name, entry, ids).await?;
        if complete && matches!(entry, ManifestEntry::Value { .. }) {
            if let Some(k) = dependency.filter(|_| dependencies.len() < 2048) {
                dependencies.push(k);
            } else {
                complete = false;
            }
        }
    }
    if let Some(key) = key.filter(|_| complete) {
        remember_manifest(key, dependencies);
    }
    Ok(())
}

fn remember_manifest(key: ManifestKey, dependencies: Vec<Key>) {
    CHECKS.with(|s| {
        let mut s = s.borrow_mut();
        if s.manifests.entries.len() < s.capacity
            && s.manifests.keys + dependencies.len() <= s.capacity
            && !s.manifests.entries.contains_key(&key)
            && dependencies.iter().all(|k| s.entries.contains_key(k))
        {
            s.manifests.keys += dependencies.len();
            s.manifests.entries.insert(key, dependencies);
        }
    });
}

fn decode(
    record: &StoredRecord,
    ports: &PortTable,
    limits: &Limits,
) -> Result<InputManifest, RuntimeError> {
    let Value::Bytes(bytes) = field(&record.payload, "input_checkpoint")? else {
        return Err(corrupt());
    };
    let checkpoint = InputManifest::decode(bytes, ports, limits).map_err(RuntimeError::corrupt)?;
    if checkpoint.to_value(limits)? != *field(&record.payload, "inputs")? {
        return Err(corrupt());
    }
    if let Some(Value::Text(hash)) = map(&record.payload)?.get("input_hash")
        && *hash != checkpoint.input_hash().to_string()
    {
        return Err(corrupt());
    }
    Ok(checkpoint)
}

async fn check_entry(
    runtime: &Runtime,
    executable: &Executable,
    ports: &PortTable,
    name: &Identifier,
    entry: &ManifestEntry,
    ids: &mut BTreeSet<ArtifactId>,
) -> Result<Option<Key>, RuntimeError> {
    if let ManifestEntry::Value {
        artifact_id,
        content_digest,
        security_labels,
    } = entry
    {
        let ty = ports.get(name.as_str()).ok_or_else(corrupt)?.value_type();
        let key = typed_key(
            *artifact_id,
            content_digest.digest(),
            security_labels,
            executable.fingerprint(),
            ty,
            &runtime.config.limits,
        );
        if key.as_ref().is_some_and(reuse) {
            ids.insert(*artifact_id);
            return Ok(key);
        }
        let (metadata, bytes) = runtime
            .store
            .recovery_artifact(
                *artifact_id,
                Some((*content_digest, security_labels.clone())),
            )
            .await?;
        let value = metadata.verify_value(&bytes, &runtime.config.limits)?;
        crate::validate_typed_value(
            &value,
            ty,
            Some(executable.schemas()),
            &runtime.config.limits,
            &executable.policy().fields().evaluator_limits,
        )
        .map_err(RuntimeError::corrupt)?;
        if let Some(k) = key {
            remember_entry(k, &metadata, &runtime.config.limits)?;
        }
        ids.insert(*artifact_id);
        return Ok(key);
    }
    Ok(None)
}

fn remember_entry(
    key: Key,
    metadata: &ArtifactMetadata,
    limits: &Limits,
) -> Result<(), RuntimeError> {
    let digest = hash_bytes(&cbor::encode(&metadata.to_value(limits)?, limits)?);
    CHECKS.with(|state| {
        let mut state = state.borrow_mut();
        if state.entries.len() < state.capacity {
            state.entries.insert(key, digest);
        }
    });
    Ok(())
}

pub(super) fn collect(value: &Value, ids: &mut BTreeSet<ArtifactId>) -> Result<(), RuntimeError> {
    let Value::Map(fields) = value else {
        return Ok(());
    };
    for name in ["inputs", "outputs", "carried", "next"] {
        if let Some(Value::Map(manifest)) = fields.get(name) {
            for (_, entry) in manifest.iter() {
                if let Value::Map(entry) = entry
                    && let Some(Value::Text(id)) = entry.get("artifact_id")
                {
                    ids.insert(id.parse().map_err(RuntimeError::corrupt)?);
                }
            }
        }
    }
    Ok(())
}

impl Recovery<'_> {
    pub(super) async fn producers(&self) -> Result<(), RuntimeError> {
        let runtime = self.runtime;
        let lease = self.lease;
        for artifact in control::all(runtime, lease, RecordFamily::Artifact).await? {
            self.check_producer(&artifact)?;
        }
        Ok(())
    }

    fn check_producer(&self, artifact: &StoredRecord) -> Result<(), RuntimeError> {
        let runtime = self.runtime;
        let lease = self.lease;
        if !artifact.final_record {
            return Err(corrupt());
        }
        let metadata = ArtifactMetadata::from_value(&artifact.payload, &runtime.config.limits)
            .map_err(RuntimeError::corrupt)?;
        let (executable, ports, port) = match metadata.producer() {
            ArtifactProducer::RunInput {
                run_id,
                extension_number,
                port,
            } => {
                if run_id != lease.run_id() {
                    return Err(corrupt());
                }
                let (executable, ports) = self.root_inputs(*extension_number)?;
                (executable, ports, port)
            },
            ArtifactProducer::NodeOutput { invocation_id, port } => {
                let (executable, ports) = self.node_outputs(invocation_id, &metadata)?;
                (executable, ports, port)
            },
        };
        check_metadata(&metadata, artifact, executable, ports, port)
    }

    fn root_inputs(
        &self,
        extension_number: u64,
    ) -> Result<(&Executable, &PortTable), RuntimeError> {
        let run_id = self.lease.run_id();
        let runtime = self.runtime;
        let scope = if extension_number == 0 {
            ScopeInstanceId::root(run_id, &runtime.config.limits)
        } else {
            ScopeInstanceId::extended_root(run_id, extension_number, &runtime.config.limits)
        }
        .map_err(RuntimeError::corrupt)?;
        let (executable, definition) = self.definitions.get(&scope).ok_or_else(corrupt)?;
        Ok((
            executable,
            &executable.document().fields().scopes[definition]
                .fields()
                .inputs,
        ))
    }

    fn node_outputs(
        &self,
        invocation_id: &InvocationId,
        metadata: &ArtifactMetadata,
    ) -> Result<(&Executable, &PortTable), RuntimeError> {
        let node = self.invocations.get(invocation_id).ok_or_else(corrupt)?;
        if metadata.security_labels() != &labels(&node.payload, &self.runtime.config.limits)? {
            return Err(corrupt());
        }
        let (_, executable, node) = origins::resolve(&self.definitions, node)?;
        Ok((executable, &node.fields().outputs))
    }
}

fn check_metadata(
    metadata: &ArtifactMetadata,
    artifact: &StoredRecord,
    executable: &Executable,
    ports: &PortTable,
    port: &Identifier,
) -> Result<(), RuntimeError> {
    if metadata.artifact_id().to_string() != artifact.key.id
        || metadata.validation_profile() != executable.fingerprint()
        || metadata.value_type() != ports.get(port.as_str()).ok_or_else(corrupt)?.value_type()
    {
        return Err(corrupt());
    }
    Ok(())
}
