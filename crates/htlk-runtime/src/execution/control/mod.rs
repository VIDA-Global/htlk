//! Cancellation/deadline transitions remain responsive while calculations run.
mod stop;
use super::{model::*, step};
use crate::{
    Runtime, RuntimeError,
    failure::{FailureCode, RuntimeFailure},
    records::{RunStatus, SecurityLabels},
    store::{DeadlineObservation, DeadlineTarget, RecordFamily, RunLease, StoredRecord},
};
use htlk_executable::cbor::Value;
use std::{collections::BTreeSet, sync::Arc};
pub(super) use stop::{Target, stop};

pub(super) fn earliest(writes: &[crate::store::RecordWrite]) -> Option<i64> {
    writes
        .iter()
        .filter_map(|write| {
            if write.final_record
                || !matches!(
                    write.key.family,
                    RecordFamily::Scope | RecordFamily::Invocation | RecordFamily::Usage
                )
            {
                return None;
            }
            match map(&write.payload).ok()?.get("deadline_ms")? {
                Value::Integer(at) => Some(*at),
                _ => None,
            }
        })
        .min()
}

pub(super) async fn all(
    runtime: &Runtime,
    lease: &RunLease,
    family: RecordFamily,
) -> Result<Vec<StoredRecord>, RuntimeError> {
    let mut rows = Vec::new();
    let mut cursor = None;
    loop {
        let page = runtime
            .store
            .records(
                lease.run_id(),
                family,
                cursor.as_deref(),
                runtime.store.config().max_page_size,
            )
            .await?;
        if page.is_empty() {
            break;
        }
        cursor = page.last().map(|r| r.key.id.clone());
        rows.extend(page);
    }
    Ok(rows)
}

pub(super) async fn enforce(runtime: Arc<Runtime>, lease: RunLease) -> Result<(), RuntimeError> {
    check(runtime, lease, None).await.map(|_| ())
}

pub(super) async fn check(
    runtime: Arc<Runtime>,
    lease: RunLease,
    cached: Option<DeadlineObservation>,
) -> Result<DeadlineObservation, RuntimeError> {
    let (observation, target) = runtime
        .store
        .deadlines(lease.run_id(), runtime.clock.now_ms()?, cached)
        .await?;
    let (target, code) = match target {
        None => return Ok(observation),
        Some(DeadlineTarget::Run) => (Target::Run, FailureCode::Timeout),
        Some(DeadlineTarget::Scope(id)) => (Target::Scope(id), FailureCode::Timeout),
        Some(DeadlineTarget::Invocation(record)) => {
            let code = node_timeout_code(&runtime, &lease, &record).await?;
            (Target::Invocation(record.key.id), code)
        },
    };
    stop(&runtime, &lease, target, code, false, vec![]).await?;
    Ok(observation)
}

pub(super) async fn node_timeout_code(
    runtime: &Runtime,
    lease: &RunLease,
    node: &StoredRecord,
) -> Result<FailureCode, RuntimeError> {
    if let Some(Value::Text(id)) = map(&node.payload)?.get("approval_wait") {
        let wait = runtime
            .store
            .record(lease.run_id(), &key(RecordFamily::Wait, id))
            .await?;
        let state = string(&wait.payload, "state")?;
        let waiting = string(&node.payload, "reason")
            .is_ok_and(|r| matches!(r.as_str(), "awaiting_approval" | "approval_resolved"));
        if waiting
            && (state == "open"
                || (state == "accepted" && string(&wait.payload, "decision")? == "deny"))
        {
            return Ok(FailureCode::ApprovalDenied);
        }
    }
    Ok(FailureCode::Timeout)
}
