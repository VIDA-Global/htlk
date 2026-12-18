//! Register protected URL requests, preserving the original error and link order.
use super::*;
#[derive(Clone, Copy)]
pub(in super::super) struct Registration<'a> {
    pub request_labels: &'a SecurityLabels,
    pub deadline: i64,
    pub maximum: usize,
}
pub(in super::super) fn register(
    db: &Db,
    scope: Scope<'_>,
    request: &McpUrlRequest,
    callback: Option<Digest>,
    registration: Registration<'_>,
    limits: &Limits,
) -> Result<Digest, StoreError> {
    let id = checked_id(scope, request, registration.deadline, limits)?;
    if let Some(previous) = existing(db, id)? {
        previous.check(request, callback)?;
        previous.merge(db, id, callback, registration.request_labels, limits)?;
        inspect(db, scope, id, limits)?;
        return Ok(id);
    }
    let Registration {
        request_labels,
        deadline,
        maximum,
    } = registration;
    capacity(db, "mcp_url_interactions", scope.owner, maximum)?;
    let merged = protection(request_labels, limits)?;
    db.execute("INSERT INTO mcp_url_interactions(url_id,owner_key,server_digest,session_id,callback_id,params,params_digest,protection,deadline_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![id.to_string(), scope.owner.key().to_string(), scope.server.to_string(), scope.session.to_string(), callback.map(|id| id.to_string()), request.params().as_bytes(), request.params().digest().to_string(), merged, deadline])?;

    Ok(id)
}
fn checked_id(
    scope: Scope<'_>,
    request: &McpUrlRequest,
    deadline: i64,
    limits: &Limits,
) -> Result<Digest, StoreError> {
    bounded(request.params().as_bytes(), limits)?;
    if deadline <= 0 {
        return Err(StoreError::Invalid);
    }
    url_id(scope, request.elicitation_id(), limits)
}
struct Previous {
    digest: String,
    callback: Option<String>,
    protection: Vec<u8>,
    consent: String,
}
fn existing(db: &Db, id: Digest) -> Result<Option<Previous>, StoreError> {
    let previous: Option<(String, Option<String>, Vec<u8>, String)> = db
        .query_row(
            "SELECT params_digest,callback_id,protection,consent FROM mcp_url_interactions WHERE url_id=?1",
            [id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    Ok(
        previous.map(|(digest, callback, protection, consent)| Previous {
            digest,
            callback,
            protection,
            consent,
        }),
    )
}
impl Previous {
    fn check(&self, request: &McpUrlRequest, callback: Option<Digest>) -> Result<(), StoreError> {
        let previous = &self.digest;
        let old_callback = &self.callback;
        let old_consent = &self.consent;
        if previous != &request.params().digest().to_string()
            || (callback.is_some()
                && old_callback.is_some()
                && old_callback != &callback.map(|id| id.to_string()))
            || (callback.is_some() && old_callback.is_none() && old_consent != "pending")
        {
            return Err(StoreError::IdempotencyConflict);
        }
        Ok(())
    }
    fn merge(
        self,
        db: &Db,
        id: Digest,
        callback: Option<Digest>,
        request_labels: &SecurityLabels,
        limits: &Limits,
    ) -> Result<(), StoreError> {
        let merged = labels(&self.protection, limits)?
            .union(request_labels, limits)
            .map_err(|_| StoreError::Invalid)?;
        db.execute(
            "UPDATE mcp_url_interactions SET protection=?2,callback_id=coalesce(callback_id,?3) WHERE url_id=?1",
            params![id.to_string(), protection(&merged, limits)?, callback.map(|id| id.to_string())],
        )?;
        Ok(())
    }
}
pub(in super::super) fn required(
    db: &Db,
    scope: Scope<'_>,
    rpc: &McpRequestId,
    required: &McpUrlRequiredError,
    registration: Registration<'_>,
    limits: &Limits,
) -> Result<Vec<Digest>, StoreError> {
    bounded(required.error().as_bytes(), limits)?;
    let request_id = cbor::encode(&rpc.to_value(), limits)?;
    bounded(&request_id, limits)?;
    let id = error_id(scope, rpc, limits)?;
    let error = Original {
        scope,
        rpc,
        required,
        registration,
        id,
    };
    error.persist(db, request_id, limits)?;
    let mut ids = Vec::new();
    for (ordinal, request) in required.interactions().iter().enumerate() {
        let url = register(db, scope, request, None, registration, limits)?;
        db.execute("INSERT INTO mcp_url_required_links VALUES(?1,?2,?3) ON CONFLICT(error_id,ordinal) DO NOTHING", params![id.to_string(), ordinal as i64, url.to_string()])?;
        ids.push(url);
    }
    Ok(ids)
}
struct Original<'a> {
    scope: Scope<'a>,
    rpc: &'a McpRequestId,
    required: &'a McpUrlRequiredError,
    registration: Registration<'a>,
    id: Digest,
}
impl Original<'_> {
    fn persist(&self, db: &Db, request_id: Vec<u8>, limits: &Limits) -> Result<(), StoreError> {
        let Self {
            scope,
            required,
            registration,
            id,
            ..
        } = *self;
        let Registration {
            request_labels,
            maximum,
            ..
        } = registration;
        let raw_digest = hash_bytes(required.error().as_bytes());
        let previous: Option<(String, Vec<u8>)> = db
            .query_row(
                "SELECT error_digest,protection FROM mcp_url_required_errors WHERE error_id=?1",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((previous, previous_labels)) = previous {
            self.merge(db, previous, previous_labels, raw_digest, limits)?;
        } else {
            capacity(db, "mcp_url_required_errors", scope.owner, maximum)?;
            db.execute(
            "INSERT INTO mcp_url_required_errors(error_id,owner_key,server_digest,session_id,request_id,error,error_digest,protection) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                id.to_string(),
                scope.owner.key().to_string(),
                scope.server.to_string(),
                scope.session.to_string(),
                request_id,
                required.error().as_bytes(),
                raw_digest.to_string(),
                protection(request_labels, limits)?
            ],
        )?;
        }
        Ok(())
    }
    fn merge(
        &self,
        db: &Db,
        previous: String,
        previous_labels: Vec<u8>,
        raw_digest: Digest,
        limits: &Limits,
    ) -> Result<(), StoreError> {
        let Self {
            scope,
            rpc,
            id,
            registration,
            ..
        } = *self;
        let request_labels = registration.request_labels;
        original_error(db, scope, rpc, limits)?;
        if previous != raw_digest.to_string() {
            return Err(StoreError::IdempotencyConflict);
        }
        let merged = labels(&previous_labels, limits)?
            .union(request_labels, limits)
            .map_err(|_| StoreError::Invalid)?;
        db.execute(
            "UPDATE mcp_url_required_errors SET protection=?2 WHERE error_id=?1",
            params![id.to_string(), protection(&merged, limits)?],
        )?;
        Ok(())
    }
}
