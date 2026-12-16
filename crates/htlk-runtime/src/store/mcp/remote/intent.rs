//! Admit the operation before comparing the durable no-retry creation identity.
use super::*;
/// Frozen tool request and original retention bounds for a remote task.
pub struct McpRemoteTaskIntent {
    /// Validated tool descriptor.
    pub descriptor: JsonDocument,
    /// Original augmented tools/call parameters.
    pub params: JsonDocument,
    /// Trusted run attribution when applicable.
    pub context: Option<McpAttemptContext>,
    /// Original deadline in milliseconds.
    pub deadline_ms: i64,
    /// Maximum retained intents for this owner.
    pub maximum: usize,
}
impl SqliteStore {
    /// Commits a unique creation intent before send. False means the logical key
    /// already exists and MUST NOT be sent again. Different params/descriptor/origin
    /// under that key are an integrity conflict, not permission for another task.
    ///
    /// # Errors
    /// Returns stale authority, malformed pins, exhausted retention or conflict.
    pub async fn claim_mcp_remote_task(
        &self,
        owner: &McpOwner,
        address: McpRemoteTaskAddress,
        intent: McpRemoteTaskIntent,
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        let address = address.scoped(owner, now_ms, &self.config.limits)?;
        intent.validate(&self.config.limits)?;
        self.remote_write(owner, address, now_ms, move |remote| remote.claim(intent))
            .await
    }
}
impl McpRemoteTaskIntent {
    fn validate(&self, limits: &Limits) -> Result<(), StoreError> {
        let Self {
            ref descriptor,
            params: ref params_doc,
            maximum,
            ..
        } = *self;
        if maximum == 0
            || maximum > 65_536
            || descriptor.as_bytes().len() > limits.max_document_bytes / 8
            || params_doc.as_bytes().len() > limits.max_document_bytes / 8
        {
            return Err(StoreError::Invalid);
        }
        htlk_analyzer::validate_mcp_descriptor(
            htlk_analyzer::McpDescriptorKind::Tool,
            descriptor,
            limits,
        )
        .map_err(|_| StoreError::Invalid)?;
        check_params(descriptor, params_doc)
    }
}
fn check_params(descriptor: &JsonDocument, params_doc: &JsonDocument) -> Result<(), StoreError> {
    let descriptor_fields = map(descriptor.value())?;
    let params = map(params_doc.value())?;
    if params.get("name") != descriptor_fields.get("name")
        || params
            .get("arguments")
            .is_some_and(|value| !matches!(value, Value::Map(_)))
    {
        return Err(StoreError::Invalid);
    }
    check_support(descriptor_fields, params)
}
fn check_support(descriptor_fields: &cbor::Map, params: &cbor::Map) -> Result<(), StoreError> {
    let support = descriptor_fields
        .get("execution")
        .and_then(|value| map(value).ok()?.get("taskSupport"));
    if !matches!(support,Some(Value::Text(support)) if support=="required" || support=="optional") {
        return Err(StoreError::Invalid);
    }
    let metadata = map(field(params, "task")?)?;
    if metadata
        .get("ttl")
        .is_some_and(|value| !matches!(value,Value::Integer(n) if *n>=0))
    {
        return Err(StoreError::Invalid);
    }
    Ok(())
}
impl Remote<'_> {
    fn claim(&self, intent: McpRemoteTaskIntent) -> Result<bool, StoreError> {
        let Self {
            tx,
            owner,
            now,
            limits,
            address: McpRemoteTaskAddress {
                session, server, ..
            },
        } = *self;
        let McpRemoteTaskIntent {
            context,
            descriptor,
            params: params_doc,
            deadline_ms,
            maximum,
        } = intent;
        let origin = context.as_ref().map(|c| c.origin.clone());
        let labels = context
            .as_ref()
            .map_or_else(SecurityLabels::default, |c| c.labels.clone());
        if context.as_ref().is_some_and(|c| c.server != server) {
            return Err(StoreError::Fenced);
        }
        let (labels, deadline) = run::admit(
            tx,
            owner,
            run::Admission {
                session,
                origin: origin.as_ref(),
                method: "tools/call",
                labels,
                deadline: deadline_ms,
            },
            now,
            limits,
        )?;
        if self.existing(&descriptor, &params_doc, origin.as_ref())? {
            return Ok(false);
        }
        let protection = self.protect(&labels, maximum)?;
        let key = self.address.key;
        tx.execute("INSERT INTO mcp_remote_tasks(intent_key,owner_key,server_digest,session_id,generation,descriptor,params,origin_run,origin_invocation,origin_attempt,protection,deadline_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",params![key.to_string(),owner.key().to_string(),server.to_string(),session.to_string(),owner.generation(),descriptor.as_bytes(),params_doc.as_bytes(),origin.as_ref().map(|o|o.run_id.as_str()),origin.as_ref().map(|o|o.invocation_id.to_string()),origin.as_ref().map(|o|o.attempt_id.to_string()),protection,deadline])?;
        self.log("remote_task_intent")?;
        Ok(true)
    }
    fn existing(
        &self,
        descriptor: &JsonDocument,
        params_doc: &JsonDocument,
        origin: Option<&McpOperationOrigin>,
    ) -> Result<bool, StoreError> {
        let Self {
            tx,
            owner,
            address: McpRemoteTaskAddress { server, key, .. },
            ..
        } = *self;
        let existing:Option<(Vec<u8>,Vec<u8>,Option<String>)>=tx.query_row("SELECT descriptor,params,origin_attempt FROM mcp_remote_tasks WHERE intent_key=?1 AND owner_key=?2 AND server_digest=?3",params![key.to_string(),owner.key().to_string(),server.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        if let Some((d, p, a)) = existing {
            if d != descriptor.as_bytes()
                || p != params_doc.as_bytes()
                || a != origin.as_ref().map(|o| o.attempt_id.to_string())
            {
                return Err(StoreError::IdempotencyConflict);
            }
            return Ok(true);
        }
        Ok(false)
    }
    fn protect(&self, labels: &SecurityLabels, maximum: usize) -> Result<Vec<u8>, StoreError> {
        let Self {
            tx, owner, limits, ..
        } = *self;
        let count: usize = tx.query_row(
            "SELECT count(*) FROM mcp_remote_tasks WHERE owner_key=?1",
            [owner.key().to_string()],
            |r| r.get(0),
        )?;
        if count >= maximum {
            return Err(StoreError::Budget);
        }
        let protection = cbor::encode(
            &labels.to_value(limits).map_err(|_| StoreError::Invalid)?,
            limits,
        )?;
        if protection.len() > limits.max_document_bytes / 8 {
            return Err(StoreError::Invalid);
        }
        Ok(protection)
    }
}
