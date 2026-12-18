//! Apply discovery before loading, then enforce structure access on each candidate.
use super::*;

impl Inspector {
    /// Page one entity family or the bounded decoded active definition document.
    /// Denied discovery/structure candidates are omitted without copying payloads.
    ///
    /// # Errors
    /// Returns invalid pin/bounds/continuation, denial of run discovery, corruption, or storage failure.
    pub async fn list_entities(
        &self,
        context: &InspectionContext,
        snapshot: &Snapshot,
        kind: EntityKind,
        page: PageRequest,
    ) -> Result<Page<EntityInspection>> {
        self.check_snapshot(context, snapshot).await?;
        self.limit(page.limit)?;
        let query = tokens::entity_query(&snapshot.reference(), &kind, self.limits())?;
        let after = self.after(&page, snapshot.position(), query)?;
        let (references, next) = self.candidates(snapshot, &kind, after, page.limit).await?;
        let items = self.visible_entities(context, snapshot, references).await?;
        Ok(Page {
            position: snapshot.position().clone(),
            items,
            next: next.map(|n| self.cursor(snapshot.position(), query, n)),
        })
    }

    async fn visible_entities(
        &self,
        context: &InspectionContext,
        snapshot: &Snapshot,
        references: Vec<Reference>,
    ) -> Result<Vec<EntityInspection>> {
        let mut items = Vec::new();
        let mut bytes = 256;
        for reference in references {
            if let Some(summary) = self.visible_summary(context, snapshot, reference).await? {
                self.charge(
                    &mut bytes,
                    tokens::inspection_value(&summary, self.limits())?,
                )?;
                items.push(summary);
            }
        }
        Ok(items)
    }

    async fn visible_summary(
        &self,
        context: &InspectionContext,
        snapshot: &Snapshot,
        reference: Reference,
    ) -> Result<Option<EntityInspection>> {
        if self.check_discovery(context, snapshot, &reference).is_err() {
            return Ok(None);
        }
        let selected = self.load(snapshot, &reference).await?;
        if self
            .authorize_structure(context, snapshot, &reference, &selected)
            .is_ok()
        {
            let summary = self.summary(snapshot, reference, &selected);
            return Ok(Some(summary));
        }
        Ok(None)
    }

    /// Follow exactly one authored or recorded relation. Candidate scans and
    /// direct-edge pages are bounded, reauthorize both endpoints, and never fetch blobs.
    ///
    /// # Errors
    /// Returns denial, invalid/mismatched reference/continuation, unknown identity, corruption, or storage failure.
    pub async fn follow_relations(
        &self,
        context: &InspectionContext,
        snapshot: &Snapshot,
        source: &Reference,
        relation: RelationKind,
        page: PageRequest,
    ) -> Result<Page<Relation>> {
        self.check_reference(context, snapshot, source).await?;
        self.limit(page.limit)?;
        self.check_discovery(context, snapshot, source)?;
        let selected = self.authorized_source(context, snapshot, source).await?;
        let query = tokens::relation_query(source, relation, self.limits())?;
        let after = self.after(&page, snapshot.position(), query)?;
        let (targets, next) = self
            .related(
                navigation::Traversal {
                    snapshot,
                    source,
                    selected: &selected,
                    relation,
                },
                after,
                page.limit,
            )
            .await?;
        let items = self
            .visible_relations(context, snapshot, source, relation, targets)
            .await?;
        Ok(Page {
            position: snapshot.position().clone(),
            items,
            next: next.map(|n| self.cursor(snapshot.position(), query, n)),
        })
    }

    async fn authorized_source(
        &self,
        context: &InspectionContext,
        snapshot: &Snapshot,
        source: &Reference,
    ) -> Result<Selected> {
        let selected = self.load(snapshot, source).await?;
        self.authorize_structure(context, snapshot, source, &selected)?;
        Ok(selected)
    }

    async fn visible_relations(
        &self,
        context: &InspectionContext,
        snapshot: &Snapshot,
        source: &Reference,
        relation: RelationKind,
        targets: Vec<Reference>,
    ) -> Result<Vec<Relation>> {
        let mut items = Vec::new();
        let mut bytes = 256;
        for target in targets {
            if self.visible_target(context, snapshot, &target).await? {
                self.charge(
                    &mut bytes,
                    tokens::relation_value(source, &target, relation)?,
                )?;
                items.push(Relation {
                    kind: relation,
                    source: source.clone(),
                    target,
                });
            }
        }
        Ok(items)
    }

    async fn visible_target(
        &self,
        context: &InspectionContext,
        snapshot: &Snapshot,
        target: &Reference,
    ) -> Result<bool> {
        let target_snapshot = if target.run_id() == snapshot.run_id() {
            snapshot.clone()
        } else {
            match self
                .open_snapshot(
                    context,
                    RunSelector::Id(target.run.clone()),
                    Some(snapshot.position()),
                )
                .await
            {
                Err(InspectionError::Denied | InspectionError::Unknown) => return Ok(false),
                result => result?,
            }
        };
        if self
            .check_discovery(context, &target_snapshot, target)
            .is_err()
        {
            return Ok(false);
        }
        let selected = match self.load(&target_snapshot, target).await {
            Err(InspectionError::Unknown) => return Ok(false),
            result => result?,
        };
        Ok(self
            .authorize_structure(context, &target_snapshot, target, &selected)
            .is_ok())
    }
}
