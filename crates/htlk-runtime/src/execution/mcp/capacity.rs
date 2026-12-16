//! Reserve calls and concurrency across a revision-checked scope ancestry.
use super::*;
use crate::store::RecordWrite;
struct Ancestry {
    keys: Vec<(String, Option<Value>)>,
    authority_checks: Vec<RecordWrite>,
}
pub(super) async fn reserve(
    runtime: &Runtime,
    lease: &RunLease,
    scope: &ScopeState,
    node: &StoredRecord,
    attempt: &str,
) -> Result<Vec<RecordWrite>, RuntimeError> {
    let Ancestry {
        keys,
        authority_checks,
    } = ancestry(runtime, lease, scope, node).await?;
    let mut writes = authority_checks;
    let mut reserved_keys = Vec::new();
    for (id, limits) in keys {
        writes.push(charge(runtime, lease, &id, limits).await?);
        reserved_keys.push(Value::Text(id));
    }
    writes.push(insert(
        RecordFamily::Reservation,
        attempt,
        object([
            ("state", Value::Text("outstanding".into())),
            ("usage_keys", Value::Array(reserved_keys)),
            ("invocation_id", Value::Text(node.key.id.clone())),
            ("calls_spent", Value::Integer(1)),
        ])?,
        false,
    ));
    Ok(writes)
}
async fn ancestry(
    runtime: &Runtime,
    lease: &RunLease,
    scope: &ScopeState,
    node: &StoredRecord,
) -> Result<Ancestry, RuntimeError> {
    let mut keys = vec![("run".to_string(), None)];
    let mut current = Some(
        runtime
            .store
            .record(lease.run_id(), &scope.record.key)
            .await?,
    );
    let mut authority_checks = vec![update(
        node,
        replace(
            &node.payload,
            [("reason", Value::Text("possibly_sent".into()))],
        )?,
        false,
    )];
    let mut seen = BTreeSet::new();
    keys.push((
        format!("node:{}", node.key.id),
        Some(field(&node.payload, "effective_limits")?.clone()),
    ));
    while let Some(record) = current {
        if !seen.insert(record.key.id.clone()) {
            return Err(err());
        }
        // Scope mounting and descendant stops revise these records. The dispatch
        // transaction must conflict with a stale ancestry or cancellation snapshot.
        authority_checks.push(update(&record, record.payload.clone(), false));
        keys.push((
            format!("scope:{}", record.key.id),
            Some(field(&record.payload, "effective_limits")?.clone()),
        ));
        current = parent(runtime, lease, &record, &mut keys).await?;
    }
    Ok(Ancestry {
        keys,
        authority_checks,
    })
}
async fn parent(
    runtime: &Runtime,
    lease: &RunLease,
    record: &StoredRecord,
    keys: &mut Vec<(String, Option<Value>)>,
) -> Result<Option<StoredRecord>, RuntimeError> {
    if let Some(Value::Text(parent)) = map(&record.payload)?.get("parent_invocation") {
        let parent = runtime
            .store
            .record(lease.run_id(), &key(RecordFamily::Invocation, parent))
            .await?;
        keys.push((
            format!("node:{}", parent.key.id),
            Some(field(&parent.payload, "effective_limits")?.clone()),
        ));
        Ok(Some(
            runtime
                .store
                .record(
                    lease.run_id(),
                    &key(
                        RecordFamily::Scope,
                        string(&parent.payload, "scope_instance_id")?,
                    ),
                )
                .await?,
        ))
    } else {
        Ok(None)
    }
}
async fn charge(
    runtime: &Runtime,
    lease: &RunLease,
    id: &str,
    limits: Option<Value>,
) -> Result<RecordWrite, RuntimeError> {
    let old = runtime
        .store
        .record(lease.run_id(), &key(RecordFamily::Usage, id))
        .await;
    let (record, value) = match old {
        Ok(record) => {
            let value = record.payload.clone();
            (Some(record), value)
        }
        Err(crate::store::StoreError::Missing) => (
            None,
            object([
                ("limits", limits.ok_or_else(err)?),
                ("calls_spent", Value::Integer(0)),
                ("concurrency_reserved", Value::Integer(0)),
            ])?,
        ),
        Err(error) => return Err(error.into()),
    };
    let value = increment(runtime, value)?;
    Ok(if let Some(record) = record {
        update(&record, value, false)
    } else {
        insert(RecordFamily::Usage, id, value, false)
    })
}
fn increment(runtime: &Runtime, value: Value) -> Result<Value, RuntimeError> {
    let limits = ExecutionLimits::from_value(field(&value, "limits")?, &runtime.config.limits)
        .map_err(RuntimeError::invariant)?;
    let spent = number(&value, "calls_spent")?;
    let concurrent = number(&value, "concurrency_reserved")?;
    if limits
        .max_mcp_calls()
        .is_some_and(|max| spent as u64 >= max)
    {
        return Err(RuntimeError::failure(FailureCode::Budget));
    }
    if limits
        .max_concurrency()
        .is_some_and(|max| concurrent as u64 >= max)
    {
        return Err(RuntimeError::failure(FailureCode::Budget));
    }
    replace(
        &value,
        [
            (
                "calls_spent",
                Value::Integer(spent.checked_add(1).ok_or_else(err)?),
            ),
            (
                "concurrency_reserved",
                Value::Integer(concurrent.checked_add(1).ok_or_else(err)?),
            ),
        ],
    )
}
pub(super) async fn release(
    runtime: &Runtime,
    lease: &RunLease,
    attempt: &str,
) -> Result<Vec<RecordWrite>, RuntimeError> {
    let reservation = match runtime
        .store
        .record(lease.run_id(), &key(RecordFamily::Reservation, attempt))
        .await
    {
        Ok(record) => record,
        Err(crate::store::StoreError::Missing) => return Ok(vec![]),
        Err(error) => return Err(error.into()),
    };
    if reservation.final_record {
        return Ok(vec![]);
    }
    let Value::Array(keys) = field(&reservation.payload, "usage_keys")? else {
        return Err(err());
    };
    let mut writes = Vec::new();
    for id in keys {
        writes.push(decrement(runtime, lease, text(id)?).await?);
    }
    writes.push(update(
        &reservation,
        replace(
            &reservation.payload,
            [("state", Value::Text("released".into()))],
        )?,
        true,
    ));
    Ok(writes)
}
async fn decrement(
    runtime: &Runtime,
    lease: &RunLease,
    id: &str,
) -> Result<RecordWrite, RuntimeError> {
    let usage = runtime
        .store
        .record(lease.run_id(), &key(RecordFamily::Usage, id))
        .await?;
    let concurrent = number(&usage.payload, "concurrency_reserved")?;
    if concurrent <= 0 {
        return Err(err());
    }
    Ok(update(
        &usage,
        replace(
            &usage.payload,
            [("concurrency_reserved", Value::Integer(concurrent - 1))],
        )?,
        false,
    ))
}
