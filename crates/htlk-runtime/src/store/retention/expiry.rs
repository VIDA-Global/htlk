//! Commit the final tombstone, header sequence and expiry event together.
use super::*;
impl SqliteStore {
    pub(crate) async fn expire_artifact(
        &self,
        metadata: &ArtifactMetadata,
        actor: &str,
        observed: i64,
        audit: i64,
    ) -> Result<RetentionDisposition, StoreError> {
        timestamp(observed)?;
        self.check_text(actor)?;
        let metadata = metadata.clone();
        let actor = actor.to_string();
        let limits = self.config.limits.clone();
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let id = metadata.artifact_id();
                if let Some(at_ms) = expired(&tx, id, &limits)? {
                    return Ok(RetentionDisposition::Expired { at_ms });
                }
                let Some((header, now)) = eligible(&tx, id, observed, audit, &limits)? else {
                    return Ok(RetentionDisposition::Protected);
                };
                publish(&tx, &header, &metadata, actor, now, &limits)?;
                tx.commit()?;
                Ok(RetentionDisposition::Expired { at_ms: now })
            })
            .await
            .map_err(StoreError::from_worker)
    }
}
fn eligible(
    tx: &rusqlite::Transaction<'_>,
    id: ArtifactId,
    observed: i64,
    audit: i64,
    limits: &Limits,
) -> Result<Option<(RunHeader, i64)>, StoreError> {
    let header = origin(tx, id, limits)?;
    let now = observed.max(header.last_time_ms);
    if !header.status.is_terminal() || protection::held(tx, &header.run_id, id, now, audit, limits)?
    {
        return Ok(None);
    }
    Ok(Some((header, now)))
}
fn origin(
    tx: &rusqlite::Transaction<'_>,
    id: ArtifactId,
    limits: &Limits,
) -> Result<RunHeader, StoreError> {
    let source: String = tx.query_row(
        "SELECT run_id FROM records WHERE family='artifact' AND record_id=?1",
        [id.to_string()],
        |r| r.get(0),
    )?;
    let run = RunId::new(source, limits).map_err(|_| StoreError::Corrupt)?;
    load_header(tx, &run)
}
fn tombstone_write(
    metadata: &ArtifactMetadata,
    now: i64,
    limits: &Limits,
) -> Result<RecordWrite, StoreError> {
    let id = metadata.artifact_id();
    let payload = Value::Map(cbor::Map::try_from_entries([
        ("artifact_id".into(), Value::Text(id.to_string())),
        ("expired_at_ms".into(), Value::Integer(now)),
        ("reason".into(), Value::Text("retention_expired".into())),
        (
            "influence_labels".into(),
            metadata
                .security_labels()
                .to_value(limits)
                .map_err(|_| StoreError::Invalid)?,
        ),
    ])?);
    let write = RecordWrite {
        key: RecordKey {
            family: RecordFamily::Tombstone,
            id: id.to_string(),
        },
        expected_revision: None,
        final_record: true,
        payload,
    };
    Ok(write)
}
fn publish(
    tx: &rusqlite::Transaction<'_>,
    header: &RunHeader,
    metadata: &ArtifactMetadata,
    actor: String,
    now: i64,
    limits: &Limits,
) -> Result<(), StoreError> {
    let run = &header.run_id;
    let id = metadata.artifact_id();
    let write = tombstone_write(metadata, now, limits)?;
    let payload = cbor::encode(&write.payload, limits)?;
    let mut transition = Transition {
        context: TransitionContext {
            command_id: id.to_string(),
            actor: actor.clone(),
            causation: "expire_artifact".into(),
            timestamp_ms: now,
        },
        writes: vec![write],
        next_status: None,
        root: None,
        expected_fingerprint: None,
    };
    let event = cbor::encode(
        &transitions::transition_body(&mut transition, limits)?,
        limits,
    )?;
    let sequence = header.sequence.checked_add(1).ok_or(StoreError::Invalid)?;
    transitions::write_checkpoint(tx, run, &transition.writes[0], 1, &payload)?;
    tx.execute(
        "UPDATE runs SET sequence=?2,last_time_ms=?3 WHERE run_id=?1",
        params![run.as_str(), sequence, now],
    )?;
    append_event(
        tx,
        run.as_str(),
        sequence,
        EventMeta {
            kind: "artifact_expired",
            actor: &actor,
            timestamp: now,
            causation: "expire_artifact",
            command: Some(&id.to_string()),
        },
        &event,
        limits,
    )?;
    Ok(())
}
