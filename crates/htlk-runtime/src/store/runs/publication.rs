//! Receipt lookup, absolute admission and checkpoint publication share one transaction.
use super::*;

pub(super) struct Publication {
    pub prepared: PreparedRun,
    pub request: HostRequest,
    pub limits: Limits,
    pub retention: i64,
}

impl AdmissionTime {
    fn sample(self, tx: &rusqlite::Transaction<'_>) -> Result<(i64, Option<i64>), StoreError> {
        let (observed, not_after_ms) = match self {
            AdmissionTime::Relative(observed) => (observed, None),
            AdmissionTime::Absolute {
                not_after_ms,
                observed,
                clock,
            } => {
                let current = clock.now_ms().map_err(StoreError::invalid)?;
                timestamp(current)?;
                (current.max(observed), Some(not_after_ms))
            },
        };
        let now = observed_time(tx, observed)?;
        Ok((now, not_after_ms))
    }
}

impl Publication {
    pub(super) fn apply(
        self,
        db: &mut rusqlite::Connection,
        time: AdmissionTime,
    ) -> Result<RunId, StoreError> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (now, not_after_ms) = time.sample(&tx)?;
        if let Some(old) = receipt(
            &tx,
            &self.request,
            now,
            &self.limits,
            not_after_ms.is_some(),
        )? {
            tx.commit()?;
            return Ok(old);
        }
        self.admit(&tx, now, not_after_ms)?;
        tx.commit()?;
        Ok(self.prepared.run_id)
    }

    fn admit(
        &self,
        tx: &rusqlite::Transaction<'_>,
        now: i64,
        not_after_ms: Option<i64>,
    ) -> Result<(), StoreError> {
        if not_after_ms.is_some_and(|deadline| now >= deadline) {
            return Err(StoreError::Deadline(FailureCode::Timeout));
        }
        let expires = self.expiry(now)?;
        self.create(tx, now)?;
        let body = self.initialize(tx, now, not_after_ms)?;
        self.publish(tx, now, expires, body)
    }

    fn expiry(&self, now: i64) -> Result<i64, StoreError> {
        let retention = self.retention;
        let expires = now.checked_add(retention).ok_or(StoreError::Invalid)?;
        if retention <= 0 {
            return Err(StoreError::Invalid);
        }
        Ok(expires)
    }

    fn create(&self, tx: &rusqlite::Transaction<'_>, now: i64) -> Result<(), StoreError> {
        let Self {
            prepared,
            request,
            limits,
            ..
        } = self;
        let graph: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM graphs WHERE fingerprint=?1)",
            [prepared.fingerprint.to_string()],
            |r| r.get(0),
        )?;
        if !graph {
            return Err(StoreError::Missing);
        }
        let root = prepared.root()?;
        let inserted=tx.execute("INSERT OR IGNORE INTO runs(run_id,fingerprint,root_scope,status,sequence,fence,last_time_ms) VALUES(?1,?2,?3,'running',1,0,?4)",params![prepared.run_id.as_str(),prepared.fingerprint.to_string(),root.to_string(),now])?;
        if inserted != 1 {
            return Err(StoreError::Conflict);
        }
        let created = cbor::encode(
            &Value::Array(vec![
                Value::Text(prepared.fingerprint.to_string()),
                Value::Text(root.to_string()),
            ]),
            limits,
        )?;
        append_event(
            tx,
            prepared.run_id.as_str(),
            1,
            EventMeta {
                kind: "run_created",
                actor: &request.principal,
                timestamp: now,
                causation: "start_run",
                command: None,
            },
            &created,
            limits,
        )?;
        Ok(())
    }

    fn initialize(
        &self,
        tx: &rusqlite::Transaction<'_>,
        now: i64,
        not_after_ms: Option<i64>,
    ) -> Result<Value, StoreError> {
        let Self {
            prepared,
            request,
            limits,
            ..
        } = self;
        let records = prepared.initial_records(now, not_after_ms)?;
        artifacts::stage_blobs(tx, &prepared.artifacts)?;
        let failed = prepared.failure.is_some();
        let mut transition = Transition {
            context: TransitionContext {
                command_id: request.key.clone(),
                actor: request.principal.clone(),
                causation: request.method.clone(),
                timestamp_ms: now,
            },
            writes: records,
            next_status: if failed {
                Some(RunStatus::Failed)
            } else {
                None
            },
            root: None,
            expected_fingerprint: Some(prepared.fingerprint),
        };
        let body = transitions::transition_body(&mut transition, limits)?;
        self.checkpoints(tx, &transition)?;
        self.references(tx)?;
        Ok(body)
    }

    fn checkpoints(
        &self,
        tx: &rusqlite::Transaction<'_>,
        transition: &Transition,
    ) -> Result<(), StoreError> {
        let Self { prepared, limits, .. } = self;
        for write in &transition.writes {
            if write.expected_revision.is_some() {
                return Err(StoreError::Invalid);
            }
            artifacts::check_artifact_write(tx, &prepared.run_id, write, limits)?;
            let payload = cbor::encode(&write.payload, limits)?;
            transitions::write_checkpoint(tx, &prepared.run_id, write, 1, &payload)?;
        }
        Ok(())
    }

    fn references(&self, tx: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
        let Self { prepared, limits, .. } = self;
        // Existing artifact aliases must still be accepted and present when
        // the new active manifest becomes a retention root.
        for (_, entry) in prepared.inputs.entries() {
            if let ManifestEntry::Value {
                artifact_id,
                content_digest,
                security_labels,
            } = entry
            {
                check_input_reference(tx, *artifact_id, *content_digest, security_labels, limits)?;
            }
        }
        Ok(())
    }

    fn publish(
        &self,
        tx: &rusqlite::Transaction<'_>,
        now: i64,
        expires: i64,
        body: Value,
    ) -> Result<(), StoreError> {
        let Self {
            prepared,
            request,
            limits,
            ..
        } = self;
        let failed = prepared.failure.is_some();
        let host = Value::Array(vec![
            Value::Text(request.principal.clone()),
            Value::Text(request.method.clone()),
            Value::Text(request.target.clone()),
            Value::Text(request.key.clone()),
            Value::Text(request.digest.to_string()),
            Value::Integer(expires),
        ]);
        let payload = cbor::encode(&Value::Array(vec![body, host]), limits)?;
        tx.execute(
            "UPDATE runs SET status=?2,sequence=2,last_time_ms=?3 WHERE run_id=?1",
            params![
                prepared.run_id.as_str(),
                if failed {
                    "failed"
                } else {
                    "running"
                },
                now
            ],
        )?;
        append_event(
            tx,
            prepared.run_id.as_str(),
            2,
            EventMeta {
                kind: "run_initialized",
                actor: &request.principal,
                timestamp: now,
                causation: &request.method,
                command: Some(&request.key),
            },
            &payload,
            limits,
        )?;
        tx.execute("INSERT INTO host_receipts(principal,method,target,idempotency_key,request_digest,run_id,expires_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(principal,method,target,idempotency_key) DO UPDATE SET request_digest=excluded.request_digest,run_id=excluded.run_id,expires_at_ms=excluded.expires_at_ms",params![request.principal,request.method,request.target,request.key,request.digest.to_string(),prepared.run_id.as_str(),expires])?;
        Ok(())
    }
}

fn check_input_reference(
    tx: &rusqlite::Transaction<'_>,
    id: ArtifactId,
    content: crate::identity::ValueDigest,
    labels: &crate::records::SecurityLabels,
    limits: &Limits,
) -> Result<(), StoreError> {
    if retention::expired(tx, id, limits)?.is_some() {
        return Err(StoreError::Expired);
    }
    let metadata = metadata(tx, id, limits)?;
    if metadata.artifact_id() != id
        || metadata.content_digest() != content
        || metadata.security_labels() != labels
    {
        return Err(StoreError::Corrupt);
    }
    let bytes_present: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM value_blobs WHERE blob_digest=?1)",
        [metadata.storage_reference().to_string()],
        |r| r.get(0),
    )?;
    if !bytes_present {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}

fn metadata(
    tx: &rusqlite::Transaction<'_>,
    id: ArtifactId,
    limits: &Limits,
) -> Result<crate::artifact::ArtifactMetadata, StoreError> {
    let mut statement =
        tx.prepare("SELECT payload,final FROM records WHERE family='artifact' AND record_id=?1")?;
    let mut rows = statement.query([id.to_string()])?;
    let row = rows.next()?.ok_or(StoreError::Missing)?;
    decode(row, limits)
}

fn decode(
    row: &rusqlite::Row<'_>,
    limits: &Limits,
) -> Result<crate::artifact::ArtifactMetadata, StoreError> {
    if !row.get::<_, bool>(1)? {
        return Err(StoreError::Corrupt);
    }
    let value = cbor::decode(
        row.get_ref(0)?.as_blob().map_err(StoreError::corrupt)?,
        limits,
    )?;
    let metadata = crate::artifact::ArtifactMetadata::from_value(&value, limits)
        .map_err(StoreError::corrupt)?;
    Ok(metadata)
}
