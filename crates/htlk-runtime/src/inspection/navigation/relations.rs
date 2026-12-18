//! Keep reverse scans bounded by the requested page, before filtering.
use super::*;

pub(in super::super) struct Traversal<'a> {
    pub snapshot: &'a Snapshot,
    pub source: &'a Reference,
    pub selected: &'a Selected,
    pub relation: RelationKind,
}

#[derive(Default)]
pub(super) struct Targets {
    pub entities: Vec<EntityId>,
    pub witness: Option<RecordKey>,
}

type PageResult = Result<(Vec<Reference>, Option<i64>)>;

impl Inspector {
    pub(in super::super) async fn related(
        &self,
        request: Traversal<'_>,
        after: i64,
        limit: usize,
    ) -> PageResult {
        let Traversal {
            snapshot,
            source,
            selected,
            relation,
        } = request;
        // Reverse containment is a bounded indexed family page. It does not load
        // a run-wide aggregate or scan until enough visible matches are found.
        if relation == RelationKind::Bindings
            && let Some(owner) = &selected.record
            && owner.key.family == RecordFamily::Invocation
        {
            return self.bindings(snapshot, owner, after, limit).await;
        }
        if let EntityId::Record(owner) = &source.entity
            && let Some(index) = reverse(owner.family, relation)
        {
            return self
                .reverse_page(snapshot, owner, index, after, limit)
                .await;
        }
        let targets = self.targets(request).await?;
        self.references(snapshot, targets, after, limit).await
    }

    async fn bindings(
        &self,
        snapshot: &Snapshot,
        owner: &StoredRecord,
        after: i64,
        limit: usize,
    ) -> PageResult {
        let prefix = format!(
            "{}:{}:",
            required_text(&owner.payload, "scope_instance_id")?,
            required_text(&owner.payload, "local_id")?
        );
        let candidates = self
            .store
            .inspection_record_page(&snapshot.stored, RecordFamily::Binding, after, limit)
            .await?;
        let next = candidates.last().map(|r| r.cursor);
        let targets = candidates
            .into_iter()
            .filter(|r| r.record.key.id.starts_with(&prefix))
            .map(|r| snapshot.reference_for(EntityId::Record(r.record.key)))
            .collect();
        Ok((targets, next))
    }

    async fn reverse_page(
        &self,
        snapshot: &Snapshot,
        owner: &RecordKey,
        (family, field_name): (RecordFamily, &str),
        after: i64,
        limit: usize,
    ) -> PageResult {
        let candidates = self
            .store
            .inspection_record_page(&snapshot.stored, family, after, limit)
            .await?;
        let next = candidates.last().map(|r| r.cursor);
        let targets = candidates
            .into_iter()
            .filter(|r| text(&r.record.payload, field_name) == Some(owner.id.as_str()))
            .map(|r| snapshot.reference_for(EntityId::Record(r.record.key)))
            .collect();
        Ok((targets, next))
    }

    async fn targets(&self, request: Traversal<'_>) -> Result<Targets> {
        let Traversal {
            snapshot,
            source,
            selected,
            relation,
        } = request;
        let mut targets = Vec::new();
        let mut witness = source.witness.clone();
        match relation {
            RelationKind::AuthoredChild
            | RelationKind::AuthoredDataflow(_)
            | RelationKind::DefinitionUse => {
                targets = self.authored_targets(&source.entity, relation).await?;
            },
            RelationKind::ExecutionChild if source.entity == EntityId::Run => {
                targets.push(record(
                    RecordFamily::Scope,
                    snapshot.stored.header().root_scope,
                ));
            },
            RelationKind::InstanceOf | RelationKind::OriginExecutable => {
                identity(&request, &mut targets, &mut witness)
            },
            RelationKind::Provenance => recorded::provenance(selected, &mut targets),
            _ => {
                if let Some(stored) = &selected.record {
                    self.recorded(snapshot, stored, relation, &mut targets, &mut witness)
                        .await?;
                }
            },
        }
        Ok(Targets {
            entities: targets,
            witness,
        })
    }

    async fn references(
        &self,
        snapshot: &Snapshot,
        targets: Targets,
        after: i64,
        limit: usize,
    ) -> PageResult {
        let Targets {
            entities: mut targets,
            witness,
        } = targets;
        // Targets are bounded by one selected record or one decoded canonical
        // document. Stable encounter ordering is independent of viewer grants.
        let mut seen = std::collections::BTreeSet::new();
        targets.retain(|entity| seen.insert(entity.clone()));
        let (targets, next) = slice(targets, after, limit);
        let mut references = Vec::new();
        for entity in targets {
            let Some(mut reference) = self.target(snapshot, entity).await? else {
                continue;
            };
            if authored::executable(&reference.entity).is_some() {
                reference.witness = witness.clone();
            }
            references.push(reference);
        }
        Ok((references, next))
    }

    async fn target(&self, snapshot: &Snapshot, entity: EntityId) -> Result<Option<Reference>> {
        let reference = if let EntityId::Record(key) = &entity
            && key.family == RecordFamily::Artifact
        {
            let id = key.id.parse().map_err(|_| InspectionError::Corrupt)?;
            match self
                .store
                .inspection_artifact_origin(snapshot.position(), id)
                .await
            {
                Ok(stored) => Snapshot { stored }.reference_for(entity),
                Err(StoreError::Missing) => return Ok(None),
                Err(error) => return Err(error.into()),
            }
        } else {
            snapshot.reference_for(entity)
        };
        Ok(Some(reference))
    }
}

fn reverse(family: RecordFamily, relation: RelationKind) -> Option<(RecordFamily, &'static str)> {
    match (family, relation) {
        (RecordFamily::Scope, RelationKind::ExecutionChild) => {
            Some((RecordFamily::Invocation, "scope_instance_id"))
        },
        (RecordFamily::Invocation, RelationKind::ExecutionChild) => {
            Some((RecordFamily::Scope, "parent_invocation"))
        },
        (RecordFamily::Invocation, RelationKind::Attempts) => {
            Some((RecordFamily::Attempt, "invocation_id"))
        },
        (RecordFamily::Invocation, RelationKind::Waits) => {
            Some((RecordFamily::Wait, "invocation_id"))
        },
        _ => None,
    }
}

fn identity(request: &Traversal<'_>, targets: &mut Vec<EntityId>, witness: &mut Option<RecordKey>) {
    let Traversal {
        source,
        selected,
        relation,
        ..
    } = *request;
    match relation {
        RelationKind::InstanceOf => {
            if let Some(identity) = &selected.identity
                && let EntityId::Record(key) = &source.entity
            {
                targets.push(identity.definition.clone());
                *witness = Some(key.clone());
            }
        },
        RelationKind::OriginExecutable => {
            if let Some(identity) = &selected.identity {
                targets.push(EntityId::Graph(identity.executable));
                if let EntityId::Record(key) = &source.entity {
                    *witness = Some(key.clone());
                }
            }
        },
        _ => {},
    }
}
