//! Verify original executable membership and instance identity at the selected pin.
use super::*;

impl Inspector {
    pub(in super::super) async fn load(
        &self,
        snapshot: &Snapshot,
        reference: &Reference,
    ) -> Result<Selected> {
        let mut selected = Selected {
            record: None,
            event: None,
            definition: None,
            identity: None,
            protection: Protection::default(),
            expired_at_ms: None,
        };
        match &reference.entity {
            EntityId::Run => {},
            EntityId::Event(sequence) => {
                return self.event(snapshot, *sequence).await;
            },
            EntityId::Record(key) => self.select_record(snapshot, key, &mut selected).await?,
            _ => {
                self.select_definition(snapshot, reference, &mut selected)
                    .await?
            },
        }
        Ok(selected)
    }

    async fn select_definition(
        &self,
        snapshot: &Snapshot,
        reference: &Reference,
        selected: &mut Selected,
    ) -> Result<()> {
        let entity = &reference.entity;
        let executable = authored::executable(entity).ok_or(InspectionError::InvalidReference)?;
        self.check_graph_membership(snapshot, reference, executable)
            .await?;
        let doc = self.document(executable).await?;
        let (value, id) = self.definition_value(&doc, entity)?;
        selected.definition = Some(value);
        selected.identity = Some(DefinitionIdentity {
            executable,
            digest: id,
            definition: entity.clone(),
            canonical_path: self.canonical_path(&doc, entity)?,
        });
        Ok(())
    }

    async fn event(&self, snapshot: &Snapshot, sequence: i64) -> Result<Selected> {
        if sequence <= 0 {
            return Err(InspectionError::InvalidReference);
        }
        let mut events = self
            .store
            .inspection_journal(&snapshot.stored, sequence - 1, 1)
            .await?;
        let event = events
            .pop()
            .filter(|e| e.sequence == sequence)
            .ok_or(InspectionError::Unknown)?;
        self.selected_event(snapshot, event).await
    }

    async fn select_record(
        &self,
        snapshot: &Snapshot,
        key: &RecordKey,
        selected: &mut Selected,
    ) -> Result<()> {
        let stored = self.store.inspection_record(&snapshot.stored, key).await?;
        selected.protection.labels = self.record_labels(snapshot, &stored).await?;
        if key.family == RecordFamily::Artifact {
            self.select_artifact(snapshot, key, selected).await?;
        }
        if matches!(key.family, RecordFamily::Scope | RecordFamily::Invocation) {
            selected.identity = Some(self.instance_identity(snapshot, &stored).await?);
        }
        if key.family == RecordFamily::Scope && scope_use(&stored.payload).is_none() {
            return Err(InspectionError::Corrupt);
        }
        selected.record = Some(stored);
        Ok(())
    }

    async fn select_artifact(
        &self,
        snapshot: &Snapshot,
        key: &RecordKey,
        selected: &mut Selected,
    ) -> Result<()> {
        let id = key.id.parse().map_err(|_| InspectionError::Corrupt)?;
        let state = self.store.inspection_artifact(&snapshot.stored, id).await?;
        selected.expired_at_ms = state.expired_at_ms;
        selected.protection.labels = state.metadata.security_labels().clone();
        selected.protection.artifact = Some(state.metadata);
        Ok(())
    }

    async fn check_graph_membership(
        &self,
        snapshot: &Snapshot,
        reference: &Reference,
        executable: Digest,
    ) -> Result<()> {
        if executable == snapshot.stored.header().fingerprint {
            return Ok(());
        }
        let witness = reference
            .witness
            .as_ref()
            .ok_or(InspectionError::InvalidReference)?;
        let witness = self
            .store
            .inspection_record(&snapshot.stored, witness)
            .await?;
        let member = match witness.key.family {
            RecordFamily::Scope | RecordFamily::Invocation => {
                text(&witness.payload, "origin_executable") == Some(executable.to_string().as_str())
            },
            RecordFamily::Extension => ["previous_fingerprint", "active_fingerprint"]
                .into_iter()
                .any(|key| text(&witness.payload, key) == Some(executable.to_string().as_str())),
            _ => false,
        };
        if !member {
            return Err(InspectionError::InvalidReference);
        }
        Ok(())
    }

    fn definition_value(
        &self,
        doc: &CanonicalDocument,
        entity: &EntityId,
    ) -> Result<(Value, Option<Digest>)> {
        let invalid = || InspectionError::Corrupt;
        match entity {
            EntityId::Graph(id) => Ok((
                doc.to_value(self.limits()).map_err(|_| invalid())?,
                Some(*id),
            )),
            EntityId::ScopeDefinition { scope, .. } => {
                let definition = doc
                    .fields()
                    .scopes
                    .get(scope)
                    .ok_or(InspectionError::Unknown)?;
                Ok((
                    definition.to_value(self.limits()).map_err(|_| invalid())?,
                    Some(*scope),
                ))
            },
            EntityId::NodeDefinition { scope, node, .. } => self.node_value(doc, scope, node),
            EntityId::EdgeDefinition { scope, edge, .. } => self.edge_value(doc, scope, edge),
            _ => Err(InspectionError::InvalidRequest),
        }
    }

    fn node_value(
        &self,
        doc: &CanonicalDocument,
        scope: &Digest,
        node: &Identifier,
    ) -> Result<(Value, Option<Digest>)> {
        let invalid = || InspectionError::Corrupt;
        let scope = doc
            .fields()
            .scopes
            .get(scope)
            .ok_or(InspectionError::Unknown)?;
        let node = scope
            .fields()
            .nodes
            .iter()
            .find(|n| n.id() == node)
            .ok_or(InspectionError::Unknown)?;
        Ok((
            node.to_value(self.limits()).map_err(|_| invalid())?,
            Some(node.digest(self.limits()).map_err(|_| invalid())?),
        ))
    }

    fn edge_value(
        &self,
        doc: &CanonicalDocument,
        scope: &Digest,
        edge: &Identifier,
    ) -> Result<(Value, Option<Digest>)> {
        let invalid = || InspectionError::Corrupt;
        let scope = doc
            .fields()
            .scopes
            .get(scope)
            .ok_or(InspectionError::Unknown)?;
        let edge = scope
            .fields()
            .edges
            .iter()
            .find(|e| e.id() == edge)
            .ok_or(InspectionError::Unknown)?;
        let value = edge.to_value(self.limits()).map_err(|_| invalid())?;
        Ok((value, None))
    }

    async fn instance_identity(
        &self,
        snapshot: &Snapshot,
        stored: &StoredRecord,
    ) -> Result<DefinitionIdentity> {
        let executable = digest(&stored.payload, "origin_executable")?;
        let id = digest(&stored.payload, "definition_digest")?;
        let entity = if stored.key.family == RecordFamily::Scope {
            EntityId::ScopeDefinition { executable, scope: id }
        } else {
            self.invocation_definition(snapshot, stored, executable)
                .await?
        };
        self.verified_identity(executable, id, entity).await
    }

    async fn verified_identity(
        &self,
        executable: Digest,
        id: Digest,
        entity: EntityId,
    ) -> Result<DefinitionIdentity> {
        // Canonical identity verification is independent of native implementations.
        let doc = self.document(executable).await?;
        if let Some(hit) = doc
            .identities
            .lock()
            .map_err(|_| InspectionError::Corrupt)?
            .get(&entity)
        {
            if hit.digest != Some(id) {
                return Err(InspectionError::Corrupt);
            }
            return Ok(hit.clone());
        }
        let (_, actual) = self.definition_value(&doc, &entity)?;
        if actual != Some(id) {
            return Err(InspectionError::Corrupt);
        }
        let identity = DefinitionIdentity {
            executable,
            digest: Some(id),
            canonical_path: self.canonical_path(&doc, &entity)?,
            definition: entity,
        };
        let mut entries = doc
            .identities
            .lock()
            .map_err(|_| InspectionError::Corrupt)?;
        if entries.len() < 64 {
            entries.insert(identity.definition.clone(), identity.clone());
        }
        Ok(identity)
    }

    async fn invocation_definition(
        &self,
        snapshot: &Snapshot,
        stored: &StoredRecord,
        executable: Digest,
    ) -> Result<EntityId> {
        let scope = self
            .store
            .inspection_record(
                &snapshot.stored,
                &RecordKey {
                    family: RecordFamily::Scope,
                    id: required_text(&stored.payload, "scope_instance_id")?.into(),
                },
            )
            .await?;
        if digest(&scope.payload, "origin_executable")? != executable {
            return Err(InspectionError::Corrupt);
        }
        Ok(EntityId::NodeDefinition {
            executable,
            scope: digest(&scope.payload, "definition_digest")?,
            node: required_text(&stored.payload, "local_id")?
                .parse()
                .map_err(|_| InspectionError::Corrupt)?,
        })
    }

    fn canonical_path(&self, doc: &CanonicalDocument, entity: &EntityId) -> Result<JsonPointer> {
        let path = match entity {
            EntityId::Graph(_) => String::new(),
            EntityId::ScopeDefinition { scope, .. } => format!("/scopes/{scope}"),
            EntityId::NodeDefinition { scope, node, .. } => {
                let definition = doc
                    .fields()
                    .scopes
                    .get(scope)
                    .ok_or(InspectionError::Unknown)?;
                let index = definition
                    .fields()
                    .nodes
                    .iter()
                    .position(|n| n.id() == node)
                    .ok_or(InspectionError::Unknown)?;
                format!("/scopes/{scope}/nodes/{index}")
            },
            EntityId::EdgeDefinition { scope, edge, .. } => {
                let definition = doc
                    .fields()
                    .scopes
                    .get(scope)
                    .ok_or(InspectionError::Unknown)?;
                let index = definition
                    .fields()
                    .edges
                    .iter()
                    .position(|e| e.id() == edge)
                    .ok_or(InspectionError::Unknown)?;
                format!("/scopes/{scope}/edges/{index}")
            },
            _ => return Err(InspectionError::InvalidRequest),
        };
        JsonPointer::new(&path, self.limits()).map_err(|_| InspectionError::Corrupt)
    }
}
