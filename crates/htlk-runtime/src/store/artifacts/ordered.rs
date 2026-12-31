//! Build a proof of a prefix of ordered transitions before any head changes.
//! A miss delegates to the sequential reducer, including its exact errors.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(in crate::store) struct OutputGroup {
    seen: BTreeSet<ArtifactId>,
    slots: BTreeSet<(String, String)>,
    pub(in crate::store) references: BTreeSet<Vec<u8>>,
    pub(in crate::store) parents: BTreeSet<Vec<u8>>,
    pub(in crate::store) outputs: Vec<Output>,
}

pub(in crate::store) struct Output {
    pub id: String,
    pub invocation: String,
    pub port: String,
    pub digest: String,
    pub profile: String,
}

impl OutputGroup {
    // Invocations precede artifacts in canonical write order. Only an exact
    // producer/output pair in this step can satisfy a new artifact. Older
    // outputs not in this group must already exist in the durable snapshot.
    pub(in crate::store) fn add(&mut self, writes: &[RecordWrite], limits: &Limits) -> Option<()> {
        let mut claims = BTreeMap::new();
        for w in writes {
            match w.key.family {
                RecordFamily::Invocation if w.final_record => {
                    let Value::Map(invocation) = &w.payload else {
                        continue;
                    };
                    if !matches!(invocation.get("status"), Some(Value::Text(s)) if s=="succeeded") {
                        continue;
                    }
                    let Value::Map(outputs) = invocation.get("outputs")? else {
                        return None;
                    };
                    let _: crate::identity::InvocationId = w.key.id.parse().ok()?;
                    for (port, entry) in outputs.iter() {
                        if let Some(id) = publication::publication_id(entry).ok()?
                            && claims.insert(id, (&w.key.id, port, invocation)).is_some()
                        {
                            return None;
                        }
                    }
                },
                RecordFamily::Artifact => {
                    if !w.final_record || w.expected_revision.is_some() {
                        return None;
                    }
                    let metadata = ArtifactMetadata::from_value(&w.payload, limits).ok()?;
                    let ArtifactProducer::NodeOutput { invocation_id, port } = metadata.producer()
                    else {
                        return None;
                    };
                    let id = metadata.artifact_id();
                    let (key, output, invocation) = claims.remove(w.key.id.as_str())?;
                    if key != &invocation_id.to_string()
                        || output != port.as_str()
                        || id.to_string() != w.key.id
                        || !self.slots.insert((key.clone(), port.to_string()))
                    {
                        return None;
                    }
                    publication::verify_output(invocation, port.as_str(), &metadata).ok()?;
                    for parent in metadata.input_artifact_ids() {
                        if !self.seen.contains(parent) {
                            self.parents.insert(parent.to_string().into_bytes());
                        }
                    }
                    // Never satisfy a missing parent retroactively with a later
                    // write in this batch, even for a self-reference.
                    if self.parents.contains(w.key.id.as_bytes()) || !self.seen.insert(id) {
                        return None;
                    }
                    self.outputs.push(Output {
                        id: w.key.id.clone(),
                        invocation: key.clone(),
                        port: port.to_string(),
                        digest: metadata.storage_reference().to_string(),
                        profile: metadata.validation_profile().to_string(),
                    });
                },
                _ => {},
            }
        }
        if !claims.is_empty() {
            return None;
        }
        retention::visit_references(writes, |id| {
            self.references.insert(id.to_string().into_bytes());
            Ok(())
        })
        .ok()
    }
}
