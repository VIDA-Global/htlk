//! Reconstruct and cross-check protected durable callback records.
use super::*;
use crate::store::db::Row;
pub(super) fn interaction(
    db: &Db,
    owner: &McpOwner,
    id: Digest,
    limits: &Limits,
) -> Result<Option<McpStoredInteraction>, StoreError> {
    let mut statement = db.prepare("SELECT session_id,request_digest,raw_digest,request,protection,generation,revision,state,deadline_ms,outstanding,reply,reply_digest,usage,send_attempts,transport_accepted,settlement_digest,work_delivery,call_charged,origin_invocation,origin_attempt,origin_run FROM mcp_interactions WHERE owner_key=?1 AND interaction_id=?2")?;
    let mut rows = statement.query(params![owner.key().to_string(), id.to_string()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let wire = Wire::read(row, limits)?;
    let ancestry = ancestry(db, owner, id, limits)?;
    let mut record = assemble(row, id, owner, wire, ancestry, limits)?;
    validate(&record, limits)?;
    if let Some(digest) = record.settlement_digest {
        settlement(db, &mut record, digest, limits)?;
    }
    Ok(Some(record))
}
fn validate(record: &McpStoredInteraction, limits: &Limits) -> Result<(), StoreError> {
    check_identity(record, limits)?;
    check_state(record)?;
    check_accounting(record)?;
    check_delivery(record)?;
    check_reply(record, limits)
}
struct Wire {
    request: Vec<u8>,
    request_digest: Digest,
    raw_digest: Digest,
    protection: Value,
    reply: Option<Vec<u8>>,
    reply_digest: Option<Digest>,
    usage: Option<Vec<u8>>,
}
impl Wire {
    fn read(row: &Row<'_>, limits: &Limits) -> Result<Self, StoreError> {
        let (request, raw_digest, request_digest) = request(row, limits)?;
        let protection = bounded_blob(row, 4, limits)?.ok_or(StoreError::Corrupt)?;
        let protection = cbor::decode(&protection, limits)?;
        let SavedReply {
            bytes: reply,
            digest: reply_digest,
        } = reply(row, &request, limits)?;
        let usage = bounded_blob(row, 12, limits)?;
        Ok(Self {
            request,
            raw_digest,
            request_digest,
            protection,
            reply,
            reply_digest,
            usage,
        })
    }
}
fn request(row: &Row<'_>, limits: &Limits) -> Result<(Vec<u8>, Digest, Digest), StoreError> {
    let request = row.get_ref(3)?.as_blob().map_err(|_| StoreError::Corrupt)?;
    if request.len() > limits.max_document_bytes / 8 {
        return Err(StoreError::Corrupt);
    }
    let raw_digest: String = row.get(2)?;
    let request_digest: String = row.get(1)?;
    let raw = hash_bytes(request);
    if raw.to_string() != raw_digest {
        return Err(StoreError::Corrupt);
    }
    let canonical = JsonDocument::new(request, limits)
        .map_err(|_| StoreError::Corrupt)?
        .digest();
    if canonical.to_string() != request_digest {
        return Err(StoreError::Corrupt);
    }
    Ok((request.to_vec(), raw, canonical))
}
struct SavedReply {
    bytes: Option<Vec<u8>>,
    digest: Option<Digest>,
}
fn reply(row: &Row<'_>, request: &[u8], limits: &Limits) -> Result<SavedReply, StoreError> {
    let reply = bounded_blob(row, 10, limits)?;
    let reply_digest: Option<String> = row.get(11)?;
    let digest = reply.as_deref().map(hash_bytes);
    if digest.map(|d| d.to_string()) != reply_digest {
        return Err(StoreError::Corrupt);
    }
    if let Some(reply) = &reply {
        if reply.len() > limits.max_document_bytes / 8 {
            return Err(StoreError::Corrupt);
        }
        validate_reply(request, reply, limits).map_err(|_| StoreError::Corrupt)?;
    }
    Ok(SavedReply {
        bytes: reply,
        digest,
    })
}
fn ancestry(
    db: &Db,
    owner: &McpOwner,
    id: Digest,
    limits: &Limits,
) -> Result<(Option<Digest>, usize), StoreError> {
    let parent: Option<Vec<u8>> = db.query_row("SELECT payload FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='interaction_parent'", params![owner.key().to_string(), id.to_string()], |row| row.get(0)).optional()?;
    let Some(parent) = parent else {
        return Ok((None, 1));
    };
    let Value::Array(values) = cbor::decode(&parent, limits)? else {
        return Err(StoreError::Corrupt);
    };
    match values.as_slice() {
        [Value::Text(parent), Value::Integer(depth @ 2..=1024)] => Ok((
            Some(parent.parse().map_err(|_| StoreError::Corrupt)?),
            *depth as usize,
        )),
        _ => Err(StoreError::Corrupt),
    }
}
fn origin(row: &Row<'_>, owner: &McpOwner) -> Result<Option<McpOperationOrigin>, StoreError> {
    Ok(
        match (
            row.get::<_, Option<String>>(18)?,
            row.get::<_, Option<String>>(19)?,
            row.get::<_, Option<String>>(20)?,
            owner.scope(),
        ) {
            (Some(invocation), Some(attempt), Some(stored_run), McpOwnerScope::Run(run))
                if stored_run == run.as_str() =>
            {
                Some(McpOperationOrigin {
                    run_id: run.clone(),
                    invocation_id: invocation.parse().map_err(|_| StoreError::Corrupt)?,
                    attempt_id: attempt.parse().map_err(|_| StoreError::Corrupt)?,
                })
            }
            (None, None, None, _) => None,
            _ => return Err(StoreError::Corrupt),
        },
    )
}
struct State {
    generation: i64,
    revision: i64,
    state: McpWorkState,
    work_delivery: McpWorkDelivery,
    deadline_ms: i64,
    outstanding: bool,
    call_charged: bool,
}
fn state(row: &Row<'_>) -> Result<State, StoreError> {
    Ok(State {
        generation: row.get(5)?,
        revision: row.get(6)?,
        state: McpWorkState::parse(&row.get::<_, String>(7)?)?,
        work_delivery: McpWorkDelivery::parse(&row.get::<_, String>(16)?)
            .ok_or(StoreError::Corrupt)?,
        deadline_ms: row.get(8)?,
        outstanding: row.get(9)?,
        call_charged: row.get(17)?,
    })
}
struct Delivery {
    send_attempts: u64,
    transport_accepted: bool,
    settlement_digest: Option<Digest>,
}
fn delivery(row: &Row<'_>) -> Result<Delivery, StoreError> {
    Ok(Delivery {
        send_attempts: row.get(13)?,
        transport_accepted: row.get(14)?,
        settlement_digest: row
            .get::<_, Option<String>>(15)?
            .map(|id| id.parse().map_err(|_| StoreError::Corrupt))
            .transpose()?,
    })
}
fn assemble(
    row: &Row<'_>,
    id: Digest,
    owner: &McpOwner,
    wire: Wire,
    (parent_interaction, depth): (Option<Digest>, usize),
    limits: &Limits,
) -> Result<McpStoredInteraction, StoreError> {
    let origin = origin(row, owner)?;
    let session = row
        .get::<_, String>(0)?
        .parse()
        .map_err(|_| StoreError::Corrupt)?;
    let labels =
        SecurityLabels::from_value(&wire.protection, limits).map_err(|_| StoreError::Corrupt)?;
    let State {
        generation,
        revision,
        state,
        work_delivery,
        deadline_ms,
        outstanding,
        call_charged,
    } = state(row)?;
    let usage = wire
        .usage
        .map(|bytes| cbor::decode(&bytes, limits))
        .transpose()?;
    let Delivery {
        send_attempts,
        transport_accepted,
        settlement_digest,
    } = delivery(row)?;
    Ok(McpStoredInteraction {
        parent_interaction,
        depth,
        origin,
        id,
        session,
        request_digest: wire.request_digest,
        raw_digest: wire.raw_digest,
        request: wire.request,
        labels,
        generation,
        revision,
        state,
        work_delivery,
        deadline_ms,
        outstanding,
        call_charged,
        reply: wire.reply,
        reply_digest: wire.reply_digest,
        usage,
        send_attempts,
        transport_accepted,
        settlement_digest,
    })
}
fn check_identity(record: &McpStoredInteraction, limits: &Limits) -> Result<(), StoreError> {
    let request_doc =
        JsonDocument::new(&record.request, limits).map_err(|_| StoreError::Corrupt)?;
    let request_id = McpRequestId::from_value(field(map(request_doc.value())?, "id")?)
        .map_err(|_| StoreError::Corrupt)?;
    if identity(
        "interaction",
        vec![
            Value::Text(record.session.to_string()),
            request_id.to_value(),
        ],
        limits,
    )? != record.id
    {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}
fn check_state(record: &McpStoredInteraction) -> Result<(), StoreError> {
    if (record.state == McpWorkState::Result && record.reply.is_none())
        || (matches!(record.state, McpWorkState::Pending | McpWorkState::Intent)
            && record.reply.is_some())
        || (record.state == McpWorkState::Pending
            && (record.call_charged || record.work_delivery != McpWorkDelivery::NotStarted))
        || (record.state == McpWorkState::Intent && !record.outstanding)
    {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}
fn check_accounting(record: &McpStoredInteraction) -> Result<(), StoreError> {
    if (record.outstanding != (record.work_delivery == McpWorkDelivery::Uncertain))
        || (record.outstanding && !record.call_charged)
        || (record.work_delivery == McpWorkDelivery::Completed && !record.call_charged)
    {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}
fn check_delivery(record: &McpStoredInteraction) -> Result<(), StoreError> {
    if record.generation <= 0
        || record.revision <= 0
        || record.deadline_ms <= 0
        || (record.transport_accepted && record.send_attempts == 0)
        || (record.settlement_digest.is_some()
            && (!matches!(record.state, McpWorkState::Cancelled | McpWorkState::Result)
                || record.outstanding))
    {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}
fn check_reply(record: &McpStoredInteraction, limits: &Limits) -> Result<(), StoreError> {
    if let Some(reply) = &record.reply {
        let delivery = if record.state == McpWorkState::Cancelled {
            McpWorkDelivery::Uncertain
        } else {
            record.work_delivery
        };
        validate_work_reply(reply, delivery, limits).map_err(|_| StoreError::Corrupt)?;
    }
    Ok(())
}
fn settlement(
    db: &Db,
    record: &mut McpStoredInteraction,
    digest: Digest,
    limits: &Limits,
) -> Result<(), StoreError> {
    let mut statement = db.prepare("SELECT digest,reply,protection,raw_digest,work_delivery,usage FROM mcp_late_results WHERE interaction_id=?1 AND digest=?2")?;
    let mut rows = statement.query(params![record.id.to_string(), digest.to_string()])?;
    let evidence = late_reply(
        rows.next()?.ok_or(StoreError::Corrupt)?,
        record.id,
        &record.request,
        limits,
    )?;
    if evidence.work_delivery != record.work_delivery
        || evidence.work_delivery == McpWorkDelivery::Uncertain
    {
        return Err(StoreError::Corrupt);
    }
    record.labels = record
        .labels
        .union(&evidence.labels, limits)
        .map_err(|_| StoreError::Corrupt)?;
    Ok(())
}
