//! Read execution links only from the selected record and its pinned scope.
use super::*;
use crate::artifact::ArtifactProducer;

impl Inspector {
    pub(super) async fn recorded(
        &self,
        snapshot: &Snapshot,
        stored: &StoredRecord,
        relation: RelationKind,
        targets: &mut Vec<EntityId>,
        witness: &mut Option<RecordKey>,
    ) -> Result<()> {
        match (relation, stored.key.family) {
            (RelationKind::ExecutionParent, _) => targets.extend(parent(stored)),
            (RelationKind::SelectedEdge, RecordFamily::Binding) => {
                self.selected_edge(snapshot, stored, targets, witness)
                    .await?
            },
            (RelationKind::Causes, _) => causes(&stored.payload, targets),
            (RelationKind::Reuses, RecordFamily::Extension) => reuse(stored, targets, witness)?,
            _ => return artifacts(stored, relation, targets),
        }
        Ok(())
    }

    async fn selected_edge(
        &self,
        snapshot: &Snapshot,
        stored: &StoredRecord,
        targets: &mut Vec<EntityId>,
        witness: &mut Option<RecordKey>,
    ) -> Result<()> {
        let Some(edge) = text(&stored.payload, "selected_edge") else {
            return Ok(());
        };
        // Runtime binding IDs are scope-instance:destination:port.
        // Split from the right: digest spellings contain `sha256:`.
        let scope_id = stored
            .key
            .id
            .rsplitn(3, ':')
            .nth(2)
            .ok_or(InspectionError::Corrupt)?;
        let scope_key = RecordKey {
            family: RecordFamily::Scope,
            id: scope_id.into(),
        };
        let scope = self
            .store
            .inspection_record(&snapshot.stored, &scope_key)
            .await?;
        targets.push(EntityId::EdgeDefinition {
            executable: digest(&scope.payload, "origin_executable")?,
            scope: digest(&scope.payload, "definition_digest")?,
            edge: edge.parse().map_err(|_| InspectionError::Corrupt)?,
        });
        *witness = Some(scope_key);
        Ok(())
    }
}

fn artifacts(
    stored: &StoredRecord,
    relation: RelationKind,
    targets: &mut Vec<EntityId>,
) -> Result<()> {
    match (relation, stored.key.family) {
        (RelationKind::WaitRequest, RecordFamily::Wait) => {
            if let Some(id) = text(&stored.payload, "request_artifact_id") {
                targets.push(record(RecordFamily::Artifact, id));
            }
        },
        (RelationKind::Produces, RecordFamily::Invocation) => return outputs(stored, targets),
        (RelationKind::SelectedArtifact, RecordFamily::Binding) => {
            return selected_artifact(stored, targets);
        },
        _ => {},
    }
    Ok(())
}

fn parent(stored: &StoredRecord) -> Option<EntityId> {
    match stored.key.family {
        RecordFamily::Scope => text(&stored.payload, "parent_invocation")
            .map(|id| record(RecordFamily::Invocation, id)),
        RecordFamily::Invocation => {
            text(&stored.payload, "scope_instance_id").map(|id| record(RecordFamily::Scope, id))
        },
        // Production responses share their attempt's key and do
        // not duplicate invocation_id. The normal target lookup
        // verifies and authorizes that attempt at this exact pin.
        RecordFamily::Response => Some(record(RecordFamily::Attempt, &stored.key.id)),
        RecordFamily::Attempt
        | RecordFamily::Wait
        | RecordFamily::Reply
        | RecordFamily::Approval => {
            text(&stored.payload, "invocation_id").map(|id| record(RecordFamily::Invocation, id))
        },
        _ => None,
    }
}

fn outputs(stored: &StoredRecord, targets: &mut Vec<EntityId>) -> Result<()> {
    if let Some(Value::Map(outputs)) = field(&stored.payload, "outputs") {
        for (_, entry) in outputs.iter() {
            if text(entry, "state") == Some("value") {
                targets.push(record(
                    RecordFamily::Artifact,
                    required_text(entry, "artifact_id")?,
                ));
            }
        }
    }
    Ok(())
}

fn selected_artifact(stored: &StoredRecord, targets: &mut Vec<EntityId>) -> Result<()> {
    if text(&stored.payload, "state") == Some("value") {
        targets.push(record(
            RecordFamily::Artifact,
            required_text(&stored.payload, "artifact_id")?,
        ));
    }
    Ok(())
}

pub(super) fn provenance(selected: &Selected, targets: &mut Vec<EntityId>) {
    if let Some(metadata) = &selected.protection.artifact {
        if let ArtifactProducer::NodeOutput { invocation_id, .. } = metadata.producer() {
            targets.push(record(RecordFamily::Invocation, invocation_id));
        }
        targets.extend(
            metadata
                .input_artifact_ids()
                .iter()
                .map(|id| record(RecordFamily::Artifact, id)),
        );
    }
}

fn reuse(
    stored: &StoredRecord,
    targets: &mut Vec<EntityId>,
    witness: &mut Option<RecordKey>,
) -> Result<()> {
    targets.push(record(
        RecordFamily::Scope,
        required_text(&stored.payload, "preserved_scope")?,
    ));
    targets.push(record(
        RecordFamily::Invocation,
        required_text(&stored.payload, "preserved_wrapper")?,
    ));
    targets.push(EntityId::Graph(digest(
        &stored.payload,
        "previous_fingerprint",
    )?));
    *witness = Some(stored.key.clone());
    Ok(())
}

fn causes(payload: &Value, targets: &mut Vec<EntityId>) {
    // Only coordinator-owned cause arrays, not arbitrary nested application values.
    if let Some(Value::Array(entries)) = field(payload, "causes") {
        for entry in entries {
            if let Some(id) = text(entry, "invocation_id") {
                targets.push(record(RecordFamily::Invocation, id));
            }
        }
    }
    if let Some(Value::Array(failures)) = field(payload, "failures") {
        for failure in failures {
            causes(failure, targets);
        }
    }
}
