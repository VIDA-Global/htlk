//! Preserve the original request and independently verify attribution in the write transaction.
use super::*;

/// An incoming callback in an exact durable session epoch.
pub struct McpInteractionIngress {
    /// Session returned by `open_mcp_epoch`.
    pub session: Digest,
    /// Original JSON-RPC request bytes.
    pub request: Vec<u8>,
    /// Request protections before applying ancestral labels.
    pub labels: SecurityLabels,
    /// Absolute upper bound on the callback lifetime.
    pub deadline_ms: i64,
    /// Observed store time.
    pub now_ms: i64,
    /// Cumulative owner record ceiling.
    pub maximum_records: usize,
}
struct Callback {
    ingress: McpInteractionIngress,
    origin: Option<McpOperationOrigin>,
    parent: Option<Digest>,
    method: String,
    id: Digest,
    request_digest: Digest,
}
impl SqliteStore {
    /// Persists an admitted server request once, preserving original bytes. Equal
    /// typed request IDs within an epoch reuse the saved record; changed content
    /// conflicts. Retention is bounded by an explicit cumulative owner row ceiling.
    ///
    /// # Errors
    /// Returns stale authority, invalid ingress/deadline, identity conflict or limits.
    pub async fn receive_mcp_interaction(
        &self,
        owner: &McpOwner,
        ingress: McpInteractionIngress,
    ) -> Result<McpStoredInteraction, StoreError> {
        host_owner(owner)?;
        self.receive_mcp_child_interaction(owner, None, None, ingress)
            .await
    }
    /// Admits a run-owned callback against its actual outstanding operation and
    /// ancestor protection/deadlines. Only roots inquiries may omit an operation.
    ///
    /// # Errors
    /// Returns invalid attribution, stale authority, deadline or representation limits.
    pub async fn receive_run_mcp_interaction(
        &self,
        owner: &McpOwner,
        origin: Option<McpOperationOrigin>,
        ingress: McpInteractionIngress,
    ) -> Result<McpStoredInteraction, StoreError> {
        if !matches!(owner.scope(), McpOwnerScope::Run(_)) {
            return Err(StoreError::Invalid);
        }
        self.receive_mcp_child_interaction(owner, origin, None, ingress)
            .await
    }
    pub(crate) async fn receive_mcp_child_interaction(
        &self,
        owner: &McpOwner,
        origin: Option<McpOperationOrigin>,
        parent: Option<Digest>,
        ingress: McpInteractionIngress,
    ) -> Result<McpStoredInteraction, StoreError> {
        let (owner, limits) = (owner.clone(), self.config.limits.clone());
        let callback = Callback::parse(ingress, origin, parent, &limits)?;
        self.connection
            .call(move |db| -> Result<_, StoreError> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let record = callback.save(&tx, &owner, &limits)?;
                tx.commit()?;
                Ok(record)
            })
            .await
            .map_err(StoreError::from_worker)
    }
}
impl McpInteractionIngress {
    fn document(&self, limits: &Limits) -> Result<JsonDocument, StoreError> {
        let Self {
            now_ms,
            deadline_ms,
            maximum_records,
            ref request,
            ..
        } = *self;
        check_lease_times(now_ms, deadline_ms)?;
        if maximum_records == 0
            || maximum_records > i64::MAX as usize
            || request.len() > limits.max_document_bytes / 8
        {
            return Err(StoreError::Invalid);
        }
        JsonDocument::new(request, limits).map_err(|_| StoreError::Invalid)
    }
}
fn check_envelope(fields: &cbor::Map) -> Result<(), StoreError> {
    if fields.get("jsonrpc") != Some(&Value::Text("2.0".into()))
        || !matches!(fields.get("method"), Some(Value::Text(_)))
        || fields.get("result").is_some()
        || fields.get("error").is_some()
        || fields
            .get("params")
            .is_some_and(|p| !matches!(p, Value::Map(_)))
    {
        return Err(StoreError::Invalid);
    }
    Ok(())
}
impl Callback {
    fn parse(
        ingress: McpInteractionIngress,
        origin: Option<McpOperationOrigin>,
        parent: Option<Digest>,
        limits: &Limits,
    ) -> Result<Self, StoreError> {
        let document = ingress.document(limits)?;
        let fields = map(document.value())?;
        let request_id =
            McpRequestId::from_value(field(fields, "id")?).map_err(|_| StoreError::Invalid)?;
        check_envelope(fields)?;
        let id = identity(
            "interaction",
            vec![
                Value::Text(ingress.session.to_string()),
                request_id.to_value(),
            ],
            limits,
        )?;
        let request_digest = document.digest();
        let Value::Text(method) = field(fields, "method")? else {
            return Err(StoreError::Invalid);
        };
        let method = method.clone();
        Ok(Self {
            ingress,
            origin,
            parent,
            id,
            method,
            request_digest,
        })
    }
    fn save(
        self,
        tx: &Db,
        owner: &McpOwner,
        limits: &Limits,
    ) -> Result<McpStoredInteraction, StoreError> {
        let now = authority(tx, owner, self.ingress.now_ms)?;
        session_authority(tx, owner, self.ingress.session, true)?;
        if let Some(old) = interaction(tx, owner, self.id, limits)? {
            if old.request_digest != self.request_digest
                || old.origin != self.origin
                || old.parent_interaction != self.parent
            {
                return Err(StoreError::IdempotencyConflict);
            }
            return Ok(old);
        }
        self.insert(Admission {
            tx,
            owner,
            now,
            limits,
        })
    }
    fn insert(self, admission: Admission<'_>) -> Result<McpStoredInteraction, StoreError> {
        let Admission {
            tx,
            owner,
            now,
            limits,
        } = admission;
        let Self {
            ingress,
            origin,
            method,
            id,
            parent,
            request_digest,
        } = self;
        let McpInteractionIngress {
            session,
            labels,
            request,
            deadline_ms,
            maximum_records,
            ..
        } = ingress;
        let (mut labels, mut deadline_ms) = run::admit(
            tx,
            owner,
            run::Admission {
                session,
                origin: origin.as_ref(),
                method: &method,
                labels,
                deadline: deadline_ms,
            },
            now,
            limits,
        )?;
        let depth = if let Some(parent) = parent {
            let previous = ancestor(tx, owner, id, parent, limits)?;
            check_parent(&previous, session, origin.as_ref(), owner)?;
            deadline_ms = deadline_ms.min(previous.deadline_ms);
            inherit_parent(&previous, &mut labels, limits)?
        } else {
            1
        };
        let protection = admission.check_capacity(&labels, deadline_ms, maximum_records)?;
        let raw_digest = hash_bytes(&request);
        tx.execute("INSERT INTO mcp_interactions(interaction_id,owner_key,session_id,request_digest,raw_digest,request,protection,generation,revision,state,deadline_ms,origin_invocation,origin_attempt,origin_run)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,1,'pending',?9,?10,?11,?12)", params![id.to_string(), owner.key().to_string(), session.to_string(), request_digest.to_string(), raw_digest.to_string(), request, protection, owner.generation(), deadline_ms,
                origin.as_ref().map(|origin| origin.invocation_id.to_string()), origin.as_ref().map(|origin| origin.attempt_id.to_string()), origin.as_ref().map(|origin| origin.run_id.as_str())])?;
        admission.log_receipt(id, request_digest, parent.map(|p| (p, depth)))?;
        interaction(tx, owner, id, limits)?.ok_or(StoreError::Missing)
    }
}
fn ancestor(
    tx: &Db,
    owner: &McpOwner,
    id: Digest,
    parent: Digest,
    limits: &Limits,
) -> Result<McpStoredInteraction, StoreError> {
    if parent == id {
        return Err(StoreError::Invalid);
    }
    let previous = interaction(tx, owner, parent, limits)?.ok_or(StoreError::Missing)?;
    let claimed: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM mcp_events WHERE owner_key=?1 AND interaction_id=?2 AND kind='host_operation_claim')", params![owner.key().to_string(), parent.to_string()], |row| row.get(0))?;
    if !claimed {
        return Err(StoreError::Fenced);
    }
    Ok(previous)
}
fn check_parent(
    previous: &McpStoredInteraction,
    session: Digest,
    origin: Option<&McpOperationOrigin>,
    owner: &McpOwner,
) -> Result<(), StoreError> {
    if previous.session != session
        || previous.origin.as_ref() != origin
        || previous.state != McpWorkState::Intent
        || !previous.outstanding
        || previous.generation != owner.generation()
    {
        return Err(StoreError::Fenced);
    }
    Ok(())
}
fn inherit_parent(
    previous: &McpStoredInteraction,
    labels: &mut SecurityLabels,
    limits: &Limits,
) -> Result<usize, StoreError> {
    *labels = labels
        .union(&previous.labels, limits)
        .map_err(|_| StoreError::Invalid)?;
    previous
        .depth
        .checked_add(1)
        .filter(|depth| *depth <= 1024)
        .ok_or(StoreError::Invalid)
}
struct Admission<'a> {
    tx: &'a Db,
    owner: &'a McpOwner,
    now: i64,
    limits: &'a Limits,
}
impl Admission<'_> {
    fn check_capacity(
        &self,
        labels: &SecurityLabels,
        deadline_ms: i64,
        maximum_records: usize,
    ) -> Result<Vec<u8>, StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
        } = *self;
        let protection = cbor::encode(
            &labels.to_value(limits).map_err(|_| StoreError::Invalid)?,
            limits,
        )?;
        if protection.len() > limits.max_document_bytes / 8 {
            return Err(StoreError::Invalid);
        }
        if now >= deadline_ms {
            return Err(StoreError::Deadline(FailureCode::Timeout));
        }
        let count: i64 = tx.query_row(
            "SELECT count(*) FROM mcp_interactions WHERE owner_key=?1",
            [owner.key().to_string()],
            |r| r.get(0),
        )?;
        if count >= maximum_records as i64 {
            return Err(StoreError::Invalid);
        }
        Ok(protection)
    }
    fn log_receipt(
        &self,
        id: Digest,
        request_digest: Digest,
        parent: Option<(Digest, usize)>,
    ) -> Result<(), StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
        } = *self;
        Event {
            interaction: Some(id),
            kind: "interaction_received",
            now,
            payload: &Value::Text(request_digest.to_string()),
        }
        .append(tx, owner, limits)?;
        if let Some((parent, depth)) = parent {
            Event {
                interaction: Some(id),
                kind: "interaction_parent",
                now,
                payload: &Value::Array(vec![
                    Value::Text(parent.to_string()),
                    Value::Integer(depth as i64),
                ]),
            }
            .append(tx, owner, limits)?;
        }
        Ok(())
    }
}
