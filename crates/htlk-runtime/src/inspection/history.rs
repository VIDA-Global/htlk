//! Bound history and change feeds by scanned positions, including filtered entries.
use super::*;
use crate::store::InspectionChange;

impl Inspector {
    /// Page structural event summaries at the exact snapshot journal bound. Raw
    /// writes, attribution, and embedded values require a separate content call.
    ///
    /// # Errors
    /// Returns invalid pin/bounds/continuation, denial of run discovery, corruption, or storage failure.
    pub async fn read_history(
        &self,
        context: &InspectionContext,
        snapshot: &Snapshot,
        entity: Option<&Reference>,
        page: PageRequest,
    ) -> Result<Page<HistoryEntry>> {
        self.check_snapshot(context, snapshot).await?;
        self.limit(page.limit)?;
        self.check_history(context, snapshot, entity).await?;
        let query = tokens::history_query(&snapshot.reference(), entity, self.limits())?;
        let after = self.after(&page, snapshot.position(), query)?;
        let events = self
            .store
            .inspection_journal(&snapshot.stored, after, page.limit)
            .await?;
        let next = events.last().map(|e| e.sequence);
        let items = self
            .visible_events(context, snapshot, entity, events)
            .await?;
        Ok(Page {
            position: snapshot.position().clone(),
            items,
            next: next.map(|n| self.cursor(snapshot.position(), query, n)),
        })
    }

    async fn check_history(
        &self,
        context: &InspectionContext,
        snapshot: &Snapshot,
        entity: Option<&Reference>,
    ) -> Result<()> {
        if let Some(entity) = entity {
            self.inspect_entity(context, snapshot, entity).await?;
            if !matches!(
                entity.entity,
                EntityId::Run | EntityId::Record(_) | EntityId::Event(_)
            ) {
                return Err(InspectionError::InvalidRequest);
            }
        }
        Ok(())
    }

    async fn visible_events(
        &self,
        context: &InspectionContext,
        snapshot: &Snapshot,
        entity: Option<&Reference>,
        events: Vec<JournalEntry>,
    ) -> Result<Vec<HistoryEntry>> {
        let mut items = Vec::new();
        let mut bytes = 256;
        for event in events {
            if !navigation::history_matches(&event, entity.map(|r| &r.entity))? {
                continue;
            }
            let reference = snapshot.reference_for(EntityId::Event(event.sequence));
            if self.check_discovery(context, snapshot, &reference).is_err() {
                continue;
            }
            let selected = self.selected_event(snapshot, event).await?;
            if self
                .authorize_structure(context, snapshot, &reference, &selected)
                .is_ok()
            {
                let event = selected.event.as_ref().expect("selected event");
                self.charge(
                    &mut bytes,
                    tokens::history_value(&reference, event, &selected.protection, self.limits())?,
                )?;
                items.push(HistoryEntry {
                    reference,
                    sequence: event.sequence,
                    event: event.event,
                    timestamp_ms: event.timestamp_ms,
                    protection: selected.protection,
                });
            }
        }
        Ok(items)
    }

    /// Read an independent, resumable store-wide committed feed. Captures a fresh
    /// upper bound by default. No shared acknowledgments or run aggregation.
    ///
    /// # Errors
    /// Returns foreign cursor/pin, invalid limit, corruption, or storage failure.
    pub async fn read_changes(
        &self,
        context: &InspectionContext,
        after: Option<&ChangeCursor>,
        through: Option<&StorePosition>,
        limit: usize,
    ) -> Result<ChangePage> {
        self.scan_changes(context, after, through, limit, None)
            .await
    }

    /// Project one run and family from the same bounded physical feed.
    /// Unrelated candidates advance the cursor without loading their snapshots.
    /// Matching entries still require all current discovery and structure checks.
    /// Use an independent cursor for each projection.
    ///
    /// # Errors
    /// Returns foreign cursor/pin, invalid limit, corruption or storage failure.
    pub async fn read_record_changes(
        &self,
        context: &InspectionContext,
        run: &RunId,
        family: RecordFamily,
        after: Option<&ChangeCursor>,
        through: Option<&StorePosition>,
        limit: usize,
    ) -> Result<ChangePage> {
        self.scan_changes(context, after, through, limit, Some((run, family)))
            .await
    }

    async fn scan_changes(
        &self,
        context: &InspectionContext,
        after: Option<&ChangeCursor>,
        through: Option<&StorePosition>,
        limit: usize,
        filter: Option<(&RunId, RecordFamily)>,
    ) -> Result<ChangePage> {
        self.limit(limit)?;
        let (pin, mut ordinal) = self.change_position(through, after).await?;
        let changes = self
            .store
            .inspection_changes(ordinal, Some(&pin), limit)
            .await?;
        let mut items = Vec::new();
        let mut bytes = 256;
        for change in changes {
            ordinal = change.cursor;
            if filter.is_some_and(|(run, family)| {
                run != &change.run_id || change.key.as_ref().is_none_or(|key| key.family != family)
            }) {
                continue;
            }
            if let Some(item) = self.visible_change(context, change, &mut bytes).await? {
                items.push(item);
            }
        }
        Ok(ChangePage {
            through: pin.clone(),
            items,
            next: ChangeCursor {
                namespace: pin.namespace().into(),
                after: ordinal,
            },
        })
    }

    async fn change_position(
        &self,
        through: Option<&StorePosition>,
        after: Option<&ChangeCursor>,
    ) -> Result<(StorePosition, i64)> {
        let pin = match through {
            Some(pin) => self.resolve_position(pin.namespace(), pin.number()).await?,
            None => self.store.inspection_position().await?,
        };
        let mut ordinal = 0;
        if let Some(cursor) = after {
            if cursor.namespace != pin.namespace() || cursor.after < 0 {
                return Err(InspectionError::InvalidCursor);
            }
            ordinal = cursor.after;
        }
        Ok((pin, ordinal))
    }

    async fn visible_change(
        &self,
        context: &InspectionContext,
        change: InspectionChange,
        bytes: &mut usize,
    ) -> Result<Option<Change>> {
        let snapshot = Snapshot {
            stored: self
                .store
                .open_inspection_snapshot(&change.run_id, Some(&change.position))
                .await?,
        };
        if !self.run_visible(context, &snapshot) {
            return Ok(None);
        }
        let reference = snapshot.reference_for(change.key.map_or(EntityId::Run, EntityId::Record));
        if self
            .check_discovery(context, &snapshot, &reference)
            .is_err()
        {
            return Ok(None);
        }
        let selected = self.load(&snapshot, &reference).await?;
        if self
            .authorize_structure(context, &snapshot, &reference, &selected)
            .is_ok()
        {
            self.charge(
                bytes,
                tokens::change_value(&reference, &change.position, change.cursor, change.sequence),
            )?;
            return Ok(Some(Change {
                reference,
                position: change.position,
                cursor: change.cursor,
                sequence: change.sequence,
            }));
        }
        Ok(None)
    }
}
