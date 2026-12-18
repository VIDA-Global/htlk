//! Record immutable terminal replies and protected late responses.
use super::*;

struct Reply {
    actor: String,
    method: String,
    response: Value,
    event: Vec<u8>,
    payload: Vec<u8>,
    write: RecordWrite,
}

impl SqliteStore {
    // Terminal outcomes are immutable; recording a host no-op receipt needs no
    // execution owner and cannot revive work. Only a single final reply is allowed.
    pub(crate) async fn terminal_receipt(
        &self,
        run: &RunId,
        write: RecordWrite,
        observed: i64,
    ) -> Result<Value, StoreError> {
        let limits = self.config.limits.clone();
        let reply = self.prepare_reply(write, observed)?;
        let run = run.clone();
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let header = load_header(&tx, &run)?;
                if !header.status.is_terminal() {
                    return Err(StoreError::Conflict);
                }
                if reply.exists(&tx, &run)? {
                    return Ok(reply.response);
                }
                reply.publish(&tx, &run, observed, &header, &limits)?;
                tx.commit()?;
                Ok(reply.response)
            })
            .await
            .map_err(StoreError::from_worker)
    }

    fn prepare_reply(&self, write: RecordWrite, observed: i64) -> Result<Reply, StoreError> {
        if write.key.family != RecordFamily::Reply
            || !write.final_record
            || write.expected_revision.is_some()
        {
            return Err(StoreError::Invalid);
        }
        self.check_text(&write.key.id)?;
        timestamp(observed)?;
        let (actor, method, response) = reply_fields(&write)?;
        let limits = self.config.limits.clone();
        let mut transition = Transition {
            context: TransitionContext {
                command_id: write.key.id.clone(),
                actor: actor.clone(),
                causation: method.clone(),
                timestamp_ms: observed,
            },
            writes: vec![write.clone()],
            next_status: None,
            root: None,
            expected_fingerprint: None,
        };
        let event = cbor::encode(
            &transitions::transition_body(&mut transition, &limits)?,
            &limits,
        )?;
        let payload = cbor::encode(&write.payload, &limits)?;
        Ok(Reply {
            actor,
            method,
            response,
            event,
            payload,
            write,
        })
    }

    pub(crate) async fn save_late_response(
        &self,
        run: &RunId,
        attempt: &str,
        response: &Value,
        labels: &crate::records::SecurityLabels,
    ) -> Result<(), StoreError> {
        let payload = cbor::encode(response, &self.config.limits)?;
        let digest = htlk_executable::digest::hash_bytes(&payload).to_string();
        let protection = cbor::encode(
            &labels
                .to_value(&self.config.limits)
                .map_err(StoreError::invalid)?,
            &self.config.limits,
        )?;
        let run = run.clone();
        let attempt = attempt.to_string();
        self.connection.call(move|db|db.execute("INSERT OR IGNORE INTO late_responses(run_id,attempt_id,content_digest,payload,protection) VALUES(?1,?2,?3,?4,?5)",params![run.as_str(),attempt,digest,payload,protection])).await.map_err(|_|StoreError::Database)?;
        Ok(())
    }
}

fn reply_fields(write: &RecordWrite) -> Result<(String, String, Value), StoreError> {
    let Value::Map(fields) = &write.payload else {
        return Err(StoreError::Invalid);
    };
    let (Some(Value::Text(actor)), Some(Value::Text(method)), Some(response)) = (
        fields.get("principal"),
        fields.get("method"),
        fields.get("response"),
    ) else {
        return Err(StoreError::Invalid);
    };
    Ok((actor.clone(), method.clone(), response.clone()))
}

impl Reply {
    fn exists(&self, tx: &rusqlite::Transaction<'_>, run: &RunId) -> Result<bool, StoreError> {
        let old: Option<Vec<u8>> = tx
            .query_row(
                "SELECT payload FROM records WHERE run_id=?1 AND family='reply' AND record_id=?2",
                params![run.as_str(), self.write.key.id],
                |r| r.get(0),
            )
            .optional()?;
        match old {
            None => Ok(false),
            Some(bytes) if bytes == self.payload => Ok(true),
            Some(_) => Err(StoreError::IdempotencyConflict),
        }
    }

    fn publish(
        &self,
        tx: &rusqlite::Transaction<'_>,
        run: &RunId,
        observed: i64,
        header: &RunHeader,
        limits: &Limits,
    ) -> Result<(), StoreError> {
        let Self {
            write,
            payload,
            actor,
            method,
            event,
            ..
        } = self;
        let now = observed.max(header.last_time_ms);
        let sequence = header.sequence.checked_add(1).ok_or(StoreError::Invalid)?;
        transitions::write_checkpoint(tx, run, write, 1, payload)?;
        tx.execute(
            "UPDATE runs SET sequence=?2,last_time_ms=?3 WHERE run_id=?1",
            params![run.as_str(), sequence, now],
        )?;
        append_event(
            tx,
            run.as_str(),
            sequence,
            EventMeta {
                kind: "terminal_receipt",
                actor,
                timestamp: now,
                causation: method,
                command: Some(&write.key.id),
            },
            event,
            limits,
        )?;
        Ok(())
    }
}
