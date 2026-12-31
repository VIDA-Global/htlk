//! Reserve calls and concurrency atomically and release only concurrency.
use super::*;

fn replace(value: &Value, updates: &[(&str, Value)]) -> Result<Value, StoreError> {
    let mut fields: std::collections::BTreeMap<_, _> = map(value)?
        .iter()
        .map(|(key, value)| (key.to_owned(), value.clone()))
        .collect();
    for (key, value) in updates {
        fields.insert((*key).into(), value.clone());
    }
    Ok(Value::Map(cbor::Map::try_from_entries(fields)?))
}

fn write(record: &StoredRecord, payload: Value, final_record: bool) -> RecordWrite {
    RecordWrite {
        key: record.key.clone(),
        expected_revision: Some(record.revision),
        final_record,
        payload,
    }
}

pub(in crate::store::mcp) fn reserve(
    tx: &rusqlite::Transaction<'_>,
    owner: &McpOwner,
    interaction: &McpStoredInteraction,
    now: i64,
    limits: &Limits,
) -> Result<(), StoreError> {
    let Some(origin) = &interaction.origin else {
        return Ok(());
    };
    let request = JsonDocument::new(&interaction.request, limits).map_err(StoreError::corrupt)?;
    let method = text(request.value(), "method")?;
    if method == "roots/list" {
        return Ok(());
    }
    let input = Admission {
        session: interaction.session,
        origin: Some(origin),
        method,
        labels: interaction.labels.clone(),
        deadline: interaction.deadline_ms,
    };
    check_admission(tx, owner, interaction, input, now, limits)?;
    let keys = reservation_keys(tx, origin, limits)?;
    let mut writes = charges(tx, origin, &keys, limits)?;
    let payload = Value::Map(cbor::Map::try_from_entries([
        ("state".into(), Value::Text("outstanding".into())),
        ("usage_keys".into(), Value::Array(keys)),
        (
            "invocation_id".into(),
            Value::Text(origin.invocation_id.to_string()),
        ),
        ("calls_spent".into(), Value::Integer(1)),
    ])?);
    writes.push(RecordWrite {
        key: RecordKey {
            family: RecordFamily::Reservation,
            id: format!("client:{}", interaction.id),
        },
        expected_revision: None,
        final_record: false,
        payload,
    });
    Change {
        id: interaction.id,
        action: "client_intent",
        writes,
    }
    .commit(tx, owner, now, limits)
}

fn check_admission(
    tx: &Db,
    owner: &McpOwner,
    interaction: &McpStoredInteraction,
    input: Admission<'_>,
    now: i64,
    limits: &Limits,
) -> Result<(), StoreError> {
    let (labels, deadline) = admit(tx, owner, input, now, limits)?;
    if labels != interaction.labels || deadline != interaction.deadline_ms {
        return Err(StoreError::Conflict);
    }
    Ok(())
}

fn reservation_keys(
    tx: &Db,
    origin: &McpOperationOrigin,
    limits: &Limits,
) -> Result<Vec<Value>, StoreError> {
    let parent = record(
        tx,
        &origin.run_id,
        RecordFamily::Reservation,
        &origin.attempt_id.to_string(),
        limits,
    )?;
    if parent.final_record
        || text(&parent.payload, "invocation_id")? != origin.invocation_id.to_string()
    {
        return Err(StoreError::Fenced);
    }
    let Value::Array(keys) = field(map(&parent.payload)?, "usage_keys")? else {
        return Err(StoreError::Corrupt);
    };
    Ok(keys.clone())
}

fn charges(
    tx: &Db,
    origin: &McpOperationOrigin,
    keys: &[Value],
    limits: &Limits,
) -> Result<Vec<RecordWrite>, StoreError> {
    checked_keys(tx, origin, keys, limits)?
        .into_iter()
        .map(|key| {
            let usage = record(tx, &origin.run_id, RecordFamily::Usage, key, limits)?;
            charge(&usage, limits)
        })
        .collect()
}

fn checked_keys<'a>(
    tx: &Db,
    origin: &McpOperationOrigin,
    keys: &'a [Value],
    limits: &Limits,
) -> Result<Vec<&'a str>, StoreError> {
    let mut remaining = usage_keys(tx, origin, limits)?;
    let mut ordered = Vec::new();
    for key in keys {
        let Value::Text(key) = key else {
            return Err(StoreError::Corrupt);
        };
        if !remaining.remove(key) {
            return Err(StoreError::Corrupt);
        }
        ordered.push(key.as_str());
    }
    if !remaining.is_empty() {
        return Err(StoreError::Corrupt);
    }
    Ok(ordered)
}

fn available(usage: &StoredRecord, limits: &Limits) -> Result<(i64, i64), StoreError> {
    let bounds = ExecutionLimits::from_value(field(map(&usage.payload)?, "limits")?, limits)
        .map_err(StoreError::corrupt)?;
    let spent = number(&usage.payload, "calls_spent")?;
    let concurrent = number(&usage.payload, "concurrency_reserved")?;
    if spent < 0 || concurrent < 0 {
        return Err(StoreError::Corrupt);
    }
    if bounds
        .max_mcp_calls()
        .is_some_and(|limit| spent as u64 >= limit)
        || bounds
            .max_concurrency()
            .is_some_and(|limit| concurrent as u64 >= limit)
    {
        return Err(StoreError::Budget);
    }
    Ok((spent, concurrent))
}

fn charge(usage: &StoredRecord, limits: &Limits) -> Result<RecordWrite, StoreError> {
    let (spent, concurrent) = available(usage, limits)?;
    Ok(write(
        usage,
        replace(
            &usage.payload,
            &[
                (
                    "calls_spent",
                    Value::Integer(spent.checked_add(1).ok_or(StoreError::Invalid)?),
                ),
                (
                    "concurrency_reserved",
                    Value::Integer(concurrent.checked_add(1).ok_or(StoreError::Invalid)?),
                ),
            ],
        )?,
        false,
    ))
}

pub(in crate::store::mcp) fn release(
    tx: &rusqlite::Transaction<'_>,
    owner: &McpOwner,
    interaction: &McpStoredInteraction,
    now: i64,
    limits: &Limits,
) -> Result<(), StoreError> {
    let Some(origin) = &interaction.origin else {
        return Ok(());
    };
    let request = JsonDocument::new(&interaction.request, limits).map_err(StoreError::corrupt)?;
    if text(request.value(), "method")? == "roots/list" {
        return Ok(());
    }
    let reservation = record(
        tx,
        &origin.run_id,
        RecordFamily::Reservation,
        &format!("client:{}", interaction.id),
        limits,
    )?;
    let keys = outstanding_keys(tx, origin, &reservation, limits)?;
    let mut writes = Vec::new();
    for key in keys {
        let usage = record(tx, &origin.run_id, RecordFamily::Usage, key, limits)?;
        writes.push(release_one(&usage)?);
    }
    writes.push(write(
        &reservation,
        replace(
            &reservation.payload,
            &[("state", Value::Text("released".into()))],
        )?,
        true,
    ));
    Change {
        id: interaction.id,
        action: "client_release",
        writes,
    }
    .commit(tx, owner, now, limits)
}

pub(super) fn outstanding_keys<'a>(
    tx: &Db,
    origin: &McpOperationOrigin,
    reservation: &'a StoredRecord,
    limits: &Limits,
) -> Result<Vec<&'a str>, StoreError> {
    if reservation.final_record
        || text(&reservation.payload, "state")? != "outstanding"
        || text(&reservation.payload, "invocation_id")? != origin.invocation_id.to_string()
        || number(&reservation.payload, "calls_spent")? != 1
    {
        return Err(StoreError::Corrupt);
    }
    let Value::Array(keys) = field(map(&reservation.payload)?, "usage_keys")? else {
        return Err(StoreError::Corrupt);
    };
    checked_keys(tx, origin, keys, limits)
}

fn release_one(usage: &StoredRecord) -> Result<RecordWrite, StoreError> {
    let concurrent = number(&usage.payload, "concurrency_reserved")?;
    if concurrent <= 0 {
        return Err(StoreError::Corrupt);
    }
    Ok(write(
        usage,
        replace(
            &usage.payload,
            &[("concurrency_reserved", Value::Integer(concurrent - 1))],
        )?,
        false,
    ))
}

struct Change {
    id: Digest,
    action: &'static str,
    writes: Vec<RecordWrite>,
}

impl Change {
    fn commit(
        self,
        tx: &rusqlite::Transaction<'_>,
        owner: &McpOwner,
        now: i64,
        limits: &Limits,
    ) -> Result<(), StoreError> {
        let Self { id, action, writes } = self;
        let McpOwnerScope::Run(run) = owner.scope() else {
            return Err(StoreError::Invalid);
        };
        let header = load_header(tx, run)?;
        let lease = RunLease {
            run_id: run.clone(),
            owner: header.owner.ok_or(StoreError::Fenced)?,
            fence: owner.generation(),
        };
        let transition = Transition {
            context: TransitionContext {
                command_id: format!("{action}:{id}"),
                actor: lease.owner.clone(),
                causation: action.into(),
                timestamp_ms: now,
            },
            writes,
            next_status: None,
            root: None,
            expected_fingerprint: Some(header.fingerprint),
        };
        transitions::PreparedTransition::new(&lease, transition, limits)?
            .apply(tx, &lease, limits)?;
        Ok(())
    }
}

fn usage_keys(
    db: &Db,
    origin: &McpOperationOrigin,
    limits: &Limits,
) -> Result<BTreeSet<String>, StoreError> {
    let mut keys = BTreeSet::from(["run".into()]);
    let mut node = record(
        db,
        &origin.run_id,
        RecordFamily::Invocation,
        &origin.invocation_id.to_string(),
        limits,
    )?;
    for _ in 0..db.max_mcp_ancestry() {
        let scope = usage_scope(db, &origin.run_id, &node, &mut keys, limits)?;
        let Some(next) = parent(db, &origin.run_id, &scope, limits)? else {
            return Ok(keys);
        };
        node = next;
    }
    Err(StoreError::Budget)
}

fn usage_scope(
    db: &Db,
    run: &RunId,
    node: &StoredRecord,
    keys: &mut BTreeSet<String>,
    limits: &Limits,
) -> Result<StoredRecord, StoreError> {
    if !keys.insert(format!("node:{}", node.key.id)) {
        return Err(StoreError::Corrupt);
    }
    let scope = record(
        db,
        run,
        RecordFamily::Scope,
        text(&node.payload, "scope_instance_id")?,
        limits,
    )?;
    if !keys.insert(format!("scope:{}", scope.key.id)) {
        return Err(StoreError::Corrupt);
    }
    Ok(scope)
}
