//! Selected-record interpretation and bounded authored/recorded navigation.
use super::*;
mod authored;
mod recorded;
mod relations;
mod selection;
pub(super) use relations::Traversal;

pub(super) const FAMILIES: &[RecordFamily] = &[
    RecordFamily::Scope,
    RecordFamily::Invocation,
    RecordFamily::Guard,
    RecordFamily::Binding,
    RecordFamily::Manifest,
    RecordFamily::Attempt,
    RecordFamily::Response,
    RecordFamily::Wait,
    RecordFamily::Reply,
    RecordFamily::Approval,
    RecordFamily::Reservation,
    RecordFamily::Usage,
    RecordFamily::Artifact,
    RecordFamily::Cancellation,
    RecordFamily::Extension,
    RecordFamily::Loop,
    RecordFamily::Timer,
    RecordFamily::Observation,
    RecordFamily::Tombstone,
];

fn field<'a>(v: &'a Value, name: &str) -> Option<&'a Value> {
    match v {
        Value::Map(m) => m.get(name),
        _ => None,
    }
}
fn text<'a>(v: &'a Value, name: &str) -> Option<&'a str> {
    match field(v, name) {
        Some(Value::Text(s)) => Some(s),
        _ => None,
    }
}
fn required_text<'a>(v: &'a Value, name: &str) -> Result<&'a str> {
    text(v, name).ok_or(InspectionError::Corrupt)
}
fn digest(v: &Value, name: &str) -> Result<Digest> {
    required_text(v, name)?
        .parse()
        .map_err(|_| InspectionError::Corrupt)
}
fn number(v: &Value, name: &str) -> Option<u64> {
    match field(v, name) {
        Some(Value::Integer(n)) => u64::try_from(*n).ok(),
        _ => None,
    }
}
fn record(family: RecordFamily, id: impl ToString) -> EntityId {
    EntityId::Record(RecordKey {
        family,
        id: id.to_string(),
    })
}
fn status(record: &StoredRecord) -> Option<&'static str> {
    let v = &record.payload;
    let (value, allowed): (&str, &[&'static str]) = match record.key.family {
        RecordFamily::Attempt => (
            text(v, "dispatch_state")?,
            &["prepared", "possibly_sent", "response_recorded"],
        ),
        RecordFamily::Wait => (
            text(v, "state")?,
            &["open", "accepted", "expired", "cancelled"],
        ),
        _ => (
            text(v, "status").or_else(|| text(v, "state"))?,
            &[
                "pending",
                "active",
                "running",
                "succeeded",
                "failed",
                "skipped",
                "cancelled",
                "open",
                "closed",
                "expired",
                "value",
                "absent",
            ],
        ),
    };
    allowed.iter().copied().find(|name| *name == value)
}
impl Inspector {
    pub(super) async fn selected_event(
        &self,
        snapshot: &Snapshot,
        event: JournalEntry,
    ) -> Result<Selected> {
        let mut labels = Vec::new();
        for write in event_writes(&event)? {
            let (Value::Text(family), Value::Text(id)) = (&write[0], &write[1]) else {
                return Err(InspectionError::Corrupt);
            };
            let family = FAMILIES
                .iter()
                .copied()
                .find(|f| f.as_str() == family)
                .ok_or(InspectionError::Corrupt)?;
            // Owner protection is selected at the same snapshot, never from the
            // independently changing latest record or MCP adjunct state.
            let record = StoredRecord {
                key: RecordKey {
                    family,
                    id: id.clone(),
                },
                revision: 1,
                final_record: false,
                payload: write[4].clone(),
            };
            labels.push(self.record_labels(snapshot, &record).await?);
        }
        let labels = SecurityLabels::combine(&labels, self.limits())
            .map_err(|_| InspectionError::Corrupt)?;
        Ok(Selected {
            record: None,
            event: Some(event),
            definition: None,
            identity: None,
            protection: Protection {
                labels,
                artifact: None,
            },
            expired_at_ms: None,
        })
    }

    fn explicit_labels(&self, value: &Value) -> Result<SecurityLabels> {
        // Only coordinator-owned top-level fields. Application values may contain
        // identically named keys, but can never assign source protection.
        let mut labels = Vec::new();
        for name in ["influence_labels", "security_labels"] {
            if let Some(value) = field(value, name) {
                labels.push(
                    SecurityLabels::from_value(value, self.limits())
                        .map_err(|_| InspectionError::Corrupt)?,
                );
            }
        }
        SecurityLabels::combine(&labels, self.limits()).map_err(|_| InspectionError::Corrupt)
    }

    async fn record_labels(
        &self,
        snapshot: &Snapshot,
        record: &StoredRecord,
    ) -> Result<SecurityLabels> {
        let own = self.explicit_labels(&record.payload)?;
        if matches!(
            record.key.family,
            RecordFamily::Artifact | RecordFamily::Scope | RecordFamily::Invocation
        ) {
            return Ok(own);
        }
        let owner = text(&record.payload, "invocation_id")
            .map(|id| RecordKey {
                family: RecordFamily::Invocation,
                id: id.into(),
            })
            .or_else(|| {
                text(&record.payload, "scope_instance_id").map(|id| RecordKey {
                    family: RecordFamily::Scope,
                    id: id.into(),
                })
            });
        let Some(owner) = owner else {
            return Ok(own);
        };
        let owner = self
            .store
            .inspection_record(&snapshot.stored, &owner)
            .await
            .map_err(|error| {
                if error == StoreError::Missing {
                    InspectionError::Corrupt
                } else {
                    error.into()
                }
            })?;
        own.union(&self.explicit_labels(&owner.payload)?, self.limits())
            .map_err(|_| InspectionError::Corrupt)
    }

    pub(super) fn summary(
        &self,
        snapshot: &Snapshot,
        reference: Reference,
        selected: &Selected,
    ) -> EntityInspection {
        let payload = selected.record.as_ref().map(|r| &r.payload);
        EntityInspection {
            run_status: (reference.entity == EntityId::Run)
                .then_some(snapshot.stored.header().status),
            sequence: (reference.entity == EntityId::Run)
                .then_some(snapshot.stored.header().sequence),
            reference,
            protection: selected.protection.clone(),
            definition: selected.identity.clone(),
            revision: selected.record.as_ref().map(|r| r.revision),
            final_record: selected.record.as_ref().map(|r| r.final_record),
            status: selected.record.as_ref().and_then(status),
            iteration: payload.and_then(|v| number(v, "iteration")),
            extension_number: payload.and_then(|v| number(v, "extension_number")),
            scope_use: selected
                .record
                .as_ref()
                .filter(|r| r.key.family == RecordFamily::Scope)
                .and_then(|r| scope_use(&r.payload)),
            event: selected.event.as_ref().map(|e| e.event),
            expired_at_ms: selected.expired_at_ms,
            attempt_number: selected
                .record
                .as_ref()
                .filter(|r| r.key.family == RecordFamily::Attempt)
                .and_then(|r| number(&r.payload, "number")),
            generation: selected
                .record
                .as_ref()
                .filter(|r| r.key.family == RecordFamily::Wait)
                .and_then(|r| number(&r.payload, "generation")),
            deadline_ms: selected.record.as_ref().and_then(|r| match r.key.family {
                RecordFamily::Scope | RecordFamily::Invocation => number(&r.payload, "deadline_ms"),
                RecordFamily::Wait => number(&r.payload, "expires_at"),
                _ => None,
            }),
        }
    }

    pub(super) async fn candidates(
        &self,
        snapshot: &Snapshot,
        kind: &EntityKind,
        after: i64,
        limit: usize,
    ) -> Result<(Vec<Reference>, Option<i64>)> {
        match kind {
            EntityKind::Records(family) => {
                let rows = self
                    .store
                    .inspection_record_page(&snapshot.stored, *family, after, limit)
                    .await?;
                let next = rows.last().map(|r| r.cursor);
                Ok((
                    rows.into_iter()
                        .map(|r| snapshot.reference_for(EntityId::Record(r.record.key)))
                        .collect(),
                    next,
                ))
            }
            EntityKind::Events => {
                let rows = self
                    .store
                    .inspection_journal(&snapshot.stored, after, limit)
                    .await?;
                let next = rows.last().map(|r| r.sequence);
                Ok((
                    rows.into_iter()
                        .map(|r| snapshot.reference_for(EntityId::Event(r.sequence)))
                        .collect(),
                    next,
                ))
            }
            EntityKind::Run => Ok(slice(vec![snapshot.reference()], after, limit)),
            EntityKind::Graph => Ok(slice(
                vec![snapshot.reference_for(EntityId::Graph(snapshot.stored.header().fingerprint))],
                after,
                limit,
            )),
            EntityKind::Definitions => {
                let entities = self.definitions(snapshot).await?;
                Ok(slice(entities, after, limit))
            }
        }
    }
    async fn definitions(&self, snapshot: &Snapshot) -> Result<Vec<Reference>> {
        let executable = snapshot.stored.header().fingerprint;
        let doc = self.document(executable).await?;
        let mut entities = Vec::new();
        for (scope, definition) in &doc.fields().scopes {
            entities.push(snapshot.reference_for(EntityId::ScopeDefinition {
                executable,
                scope: *scope,
            }));
            for node in &definition.fields().nodes {
                entities.push(snapshot.reference_for(EntityId::NodeDefinition {
                    executable,
                    scope: *scope,
                    node: node.id().clone(),
                }));
            }
            for edge in &definition.fields().edges {
                entities.push(snapshot.reference_for(EntityId::EdgeDefinition {
                    executable,
                    scope: *scope,
                    edge: edge.id().clone(),
                }));
            }
        }
        Ok(entities)
    }
}
fn slice<T>(items: Vec<T>, after: i64, limit: usize) -> (Vec<T>, Option<i64>) {
    let start = usize::try_from(after).unwrap_or(usize::MAX);
    let end = start.saturating_add(limit).min(items.len());
    let more = end < items.len();
    let result = items.into_iter().skip(start).take(limit).collect();
    (result, more.then_some(end as i64))
}
fn scope_use(payload: &Value) -> Option<htlk_analyzer::ScopeUse> {
    match field(payload, "scope_use")? {
        Value::Array(a) if a.as_slice() == [Value::Text("root".into())] => {
            Some(htlk_analyzer::ScopeUse::Root)
        }
        Value::Array(a) if a.len() == 3 && a[0] == Value::Text("node".into()) => {
            let (Value::Text(scope), Value::Text(node)) = (&a[1], &a[2]) else {
                return None;
            };
            Some(htlk_analyzer::ScopeUse::Node {
                scope: scope.parse().ok()?,
                node: node.parse().ok()?,
            })
        }
        _ => None,
    }
}

fn event_writes(event: &JournalEntry) -> Result<Vec<&[Value]>> {
    let body = match event.event {
        JournalEvent::RecordsCommitted => match &event.payload {
            Value::Array(a) => a.get(2),
            _ => None,
        },
        JournalEvent::RunInitialized => match &event.payload {
            Value::Array(a) => a.first(),
            _ => None,
        },
        JournalEvent::TerminalReceipt | JournalEvent::ArtifactExpired => Some(&event.payload),
        _ => return Ok(Vec::new()),
    };
    let Some(Value::Array(body)) = body else {
        return Err(InspectionError::Corrupt);
    };
    parse_writes(body)
}
fn parse_writes(body: &[Value]) -> Result<Vec<&[Value]>> {
    let Some(Value::Array(writes)) = body.first() else {
        return Err(InspectionError::Corrupt);
    };
    writes
        .iter()
        .map(|w| match w {
            Value::Array(a) if a.len() == 5 => Ok(a.as_slice()),
            _ => Err(InspectionError::Corrupt),
        })
        .collect()
}
pub(super) fn history_matches(event: &JournalEntry, entity: Option<&EntityId>) -> Result<bool> {
    match entity {
        None | Some(EntityId::Run) => Ok(true),
        Some(EntityId::Event(sequence)) => Ok(event.sequence == *sequence),
        Some(EntityId::Record(key)) => Ok(event_writes(event)?.iter().any(|w| {
            w[0] == Value::Text(key.family.as_str().into()) && w[1] == Value::Text(key.id.clone())
        })),
        _ => Err(InspectionError::InvalidRequest),
    }
}
