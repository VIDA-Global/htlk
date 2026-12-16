//! Distinct host and native claims consume a single charged work reservation.
use super::*;
impl SqliteStore {
    /// Claims the single actual host operation covered by an interaction's already
    /// committed reservation. The protected descriptor records host routing/input
    /// evidence, never server authority. A second claim cannot dispatch again.
    ///
    /// # Errors
    /// Returns stale ownership/session, expiry, cancellation, an existing claim,
    /// missing accounting or invalid bounded evidence.
    pub async fn claim_mcp_host_operation(
        &self,
        owner: &McpOwner,
        id: Digest,
        labels: SecurityLabels,
        descriptor: JsonDocument,
        now_ms: i64,
    ) -> Result<Digest, StoreError> {
        timestamp(now_ms)?;
        if descriptor.as_bytes().len() > self.config.limits.max_document_bytes / 8 {
            return Err(StoreError::Invalid);
        }
        self.with_work(owner, id, now_ms, move |work| {
            work.claim_host(labels, descriptor)
        })
        .await
    }
    pub(crate) async fn claim_mcp_native_operation(
        &self,
        owner: &McpOwner,
        id: Digest,
        claim: Digest,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        timestamp(now_ms)?;
        self.with_work(owner, id, now_ms, move |work| work.claim_native(claim))
            .await
    }
    pub(crate) async fn retain_mcp_native_outcome(
        &self,
        owner: &McpOwner,
        id: Digest,
        payload: Value,
        labels: SecurityLabels,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        timestamp(now_ms)?;
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        if cbor::encode(&payload, &limits)?.len() > limits.max_document_bytes / 8 {
            return Err(StoreError::Invalid);
        }
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let record = native_intent(&tx, &owner, id, &limits)?;
                protect(&tx, &record, &labels, &limits)?;
                retain(&tx, &owner, id, now_ms, &payload, &limits)?;
                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(StoreError::from_worker)
    }

    pub(crate) async fn mcp_host_work_evidence(
        &self,
        owner: &McpOwner,
        id: Digest,
    ) -> Result<
        (
            McpStoredInteraction,
            Option<crate::mcp::client::McpHostWorkEvidence>,
        ),
        StoreError,
    > {
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        self.connection.call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction()?;
            let record = interaction(&tx, &owner, id, &limits)?.ok_or(StoreError::Missing)?;
            let claim: Option<Vec<u8>> = tx.query_row("SELECT payload FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='host_operation_claim'", params![owner.key().to_string(), id.to_string()], |row| row.get(0)).optional()?;
            let Some(claim) = claim else { return Ok((record, None)); };
            let (claim_id, descriptor) = decode_claim(&claim, &record, &limits)?;
            let outcome: Option<Vec<u8>> = tx.query_row("SELECT payload FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='native_operation_outcome'", params![owner.key().to_string(), id.to_string()], |row| row.get(0)).optional()?;
            let evidence = crate::mcp::client::McpHostWorkEvidence { claim_id, descriptor, native_outcome: outcome.map(|bytes| cbor::decode(&bytes, &limits)).transpose()? };
            tx.commit()?;
            Ok((record, Some(evidence)))
        }).await.map_err(StoreError::from_worker)
    }
}
fn receipt(record: &McpStoredInteraction, limits: &Limits) -> Result<Digest, StoreError> {
    let fields = Value::Array(vec![
        Value::Text("htlk.mcp-host-work/1".into()),
        Value::Text(record.id.to_string()),
        Value::Text(record.request_digest.to_string()),
    ]);
    Ok(JsonDocument::from_value(&fields, limits)
        .map_err(StoreError::invalid)?
        .digest())
}

fn decode_claim(
    bytes: &[u8],
    record: &McpStoredInteraction,
    limits: &Limits,
) -> Result<(Digest, Value), StoreError> {
    let Value::Array(fields) = cbor::decode(bytes, limits)? else {
        return Err(StoreError::Corrupt);
    };
    let Ok([Value::Text(id), descriptor]) = <[Value; 2]>::try_from(fields) else {
        return Err(StoreError::Corrupt);
    };
    let expected = receipt(record, limits)?;
    if id != expected.to_string() {
        return Err(StoreError::Corrupt);
    }
    Ok((expected, descriptor))
}

impl Work<'_, '_> {
    fn claim_host(
        &self,
        labels: SecurityLabels,
        descriptor: JsonDocument,
    ) -> Result<Digest, StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
            ref old,
        } = *self;
        let id = old.id;
        self.check_host()?;
        self.check_origin()?;
        let claimed: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='host_operation_claim')", params![owner.key().to_string(), id.to_string()], |row| row.get(0))?;
        if claimed {
            return Err(StoreError::Conflict);
        }
        protect(tx, old, &labels, limits)?;
        let receipt = receipt(old, limits)?;
        Event {
            interaction: Some(id),
            kind: "host_operation_claim",
            now,
            payload: &Value::Array(vec![
                Value::Text(receipt.to_string()),
                descriptor.value().clone(),
            ]),
        }
        .append(tx, owner, limits)?;
        Ok(receipt)
    }
    fn check_host(&self) -> Result<(), StoreError> {
        let Self {
            tx, owner, ref old, ..
        } = *self;
        session_authority(tx, owner, old.session, true)?;
        if old.generation != owner.generation() {
            return Err(StoreError::Fenced);
        }
        if old.state != McpWorkState::Intent || !old.call_charged || !old.outstanding {
            return Err(StoreError::Terminal);
        }
        self.check_deadline()?;
        checked_usage(tx, owner)?;
        Ok(())
    }
    fn check_origin(&self) -> Result<(), StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
            ref old,
        } = *self;
        let request = JsonDocument::new(&old.request, limits).map_err(StoreError::corrupt)?;
        let Value::Text(method) = field(map(request.value())?, "method")? else {
            return Err(StoreError::Corrupt);
        };
        run::admit(
            tx,
            owner,
            run::Admission {
                session: old.session,
                origin: old.origin.as_ref(),
                method,
                labels: old.labels.clone(),
                deadline: old.deadline_ms,
            },
            now,
            limits,
        )?;
        Ok(())
    }
    fn claim_native(&self, claim: Digest) -> Result<(), StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
            ref old,
        } = *self;
        let id = old.id;
        session_authority(tx, owner, old.session, true)?;
        if old.generation != owner.generation()
            || old.state != McpWorkState::Intent
            || !old.outstanding
        {
            return Err(StoreError::Fenced);
        }
        self.check_deadline()?;
        self.check_claim(claim)?;
        self.check_origin()?;
        Event {
            interaction: Some(id),
            kind: "native_operation_intent",
            now,
            payload: &Value::Text(claim.to_string()),
        }
        .append(tx, owner, limits)?;
        Ok(())
    }
    fn check_claim(&self, claim: Digest) -> Result<(), StoreError> {
        let Self {
            tx, owner, limits, ..
        } = *self;
        let id = self.old.id;
        let payload: Vec<u8> = tx.query_row("SELECT payload FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='host_operation_claim'", params![owner.key().to_string(), id.to_string()], |row| row.get(0)).optional()?.ok_or(StoreError::Missing)?;
        let (expected, _) = decode_claim(&payload, &self.old, limits)?;
        if expected != claim {
            return Err(StoreError::Fenced);
        }
        let existing: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='native_operation_intent')", params![owner.key().to_string(), id.to_string()], |row| row.get(0))?;
        if existing {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }
}
fn protect(
    tx: &Db,
    record: &McpStoredInteraction,
    labels: &SecurityLabels,
    limits: &Limits,
) -> Result<(), StoreError> {
    let id = record.id;
    let protection = record
        .labels
        .union(labels, limits)
        .map_err(StoreError::invalid)?;
    let protection = cbor::encode(
        &protection.to_value(limits).map_err(StoreError::invalid)?,
        limits,
    )?;
    if protection.len() > limits.max_document_bytes / 8 {
        return Err(StoreError::Invalid);
    }
    tx.execute(
        "UPDATE mcp_interactions SET protection=?2,revision=revision+1 WHERE interaction_id=?1",
        params![id.to_string(), protection],
    )?;
    Ok(())
}
fn native_intent(
    tx: &Db,
    owner: &McpOwner,
    id: Digest,
    limits: &Limits,
) -> Result<McpStoredInteraction, StoreError> {
    let record = interaction(tx, owner, id, limits)?.ok_or(StoreError::Missing)?;
    let claimed: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='native_operation_intent')", params![owner.key().to_string(), id.to_string()], |row| row.get(0))?;
    if !claimed {
        return Err(StoreError::Missing);
    }
    Ok(record)
}
fn retain(
    tx: &Db,
    owner: &McpOwner,
    id: Digest,
    now_ms: i64,
    payload: &Value,
    limits: &Limits,
) -> Result<(), StoreError> {
    let old: Option<Vec<u8>> = tx.query_row("SELECT payload FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='native_operation_outcome'", params![owner.key().to_string(), id.to_string()], |row| row.get(0)).optional()?;
    if let Some(old) = old {
        if cbor::decode(&old, limits)? != *payload {
            return Err(StoreError::Conflict);
        }
    } else {
        Event {
            interaction: Some(id),
            kind: "native_operation_outcome",
            now: now_ms,
            payload,
        }
        .append(tx, owner, limits)?;
    }
    Ok(())
}
