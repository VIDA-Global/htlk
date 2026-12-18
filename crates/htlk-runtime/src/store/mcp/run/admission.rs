//! Recheck the live operation and every ancestor before authorizing client work.
use super::*;
pub(in crate::store::mcp) struct Admission<'a> {
    pub session: Digest,
    pub origin: Option<&'a McpOperationOrigin>,
    pub method: &'a str,
    pub labels: SecurityLabels,
    pub deadline: i64,
}
type Bounds = Result<(SecurityLabels, i64), StoreError>;
pub(in crate::store::mcp) fn admit(
    db: &Db,
    owner: &McpOwner,
    input: Admission<'_>,
    now: i64,
    limits: &Limits,
) -> Bounds {
    let Admission {
        session,
        origin,
        method,
        labels,
        deadline,
    } = input;
    let McpOwnerScope::Run(run) = owner.scope() else {
        if origin.is_some() {
            return Err(StoreError::Invalid);
        }
        return Ok((labels, deadline));
    };
    let Some(origin) = origin else {
        if method != "roots/list" {
            return Err(StoreError::Invalid);
        }
        return roots(db, run, labels, deadline, now, limits);
    };
    if &origin.run_id != run {
        return Err(StoreError::Fenced);
    }
    let ancestry = Ancestry {
        db,
        owner,
        run,
        limits,
    };
    let (node, attempt) = ancestry.operation(origin, session)?;
    let (labels, deadline) = initial(&node, &attempt, labels, deadline, limits)?;
    let (labels, deadline) = ancestry.walk(node, labels, deadline)?;
    if now >= deadline {
        return Err(StoreError::Deadline(FailureCode::Timeout));
    }
    Ok((labels, deadline))
}
fn roots(
    db: &Db,
    run: &RunId,
    mut labels: SecurityLabels,
    mut deadline: i64,
    now: i64,
    limits: &Limits,
) -> Bounds {
    let header = load_header(db, run)?;
    let scope = record(
        db,
        run,
        RecordFamily::Scope,
        &header.root_scope.to_string(),
        limits,
    )?;
    labels = labels
        .union(&protection(&scope.payload, limits)?, limits)
        .map_err(StoreError::invalid)?;
    deadline = deadline.min(number(&scope.payload, "deadline_ms")?);
    if now >= deadline {
        return Err(StoreError::Deadline(FailureCode::Timeout));
    }
    Ok((labels, deadline))
}
struct Ancestry<'a> {
    db: &'a Db,
    owner: &'a McpOwner,
    run: &'a RunId,
    limits: &'a Limits,
}
impl Ancestry<'_> {
    fn operation(
        &self,
        origin: &McpOperationOrigin,
        session: Digest,
    ) -> Result<(StoredRecord, StoredRecord), StoreError> {
        let Self {
            db,
            owner,
            run,
            limits,
        } = *self;
        let attempt = record(
            db,
            run,
            RecordFamily::Attempt,
            &origin.attempt_id.to_string(),
            limits,
        )?;
        let node = record(
            db,
            run,
            RecordFamily::Invocation,
            &origin.invocation_id.to_string(),
            limits,
        )?;
        check_identity(&attempt, &node, origin, limits)?;
        check_live(&attempt, &node, owner)?;
        server_matches(db, session, &attempt)?;
        Ok((node, attempt))
    }
    fn walk(&self, node: StoredRecord, mut labels: SecurityLabels, mut deadline: i64) -> Bounds {
        let Self {
            db, run, limits, ..
        } = *self;
        let mut node = node;
        let mut seen = BTreeSet::new();
        // Bound record reads independently of the visited identity set.
        for _ in 0..1024 {
            visit(&node, &mut seen)?;
            inherit(&node, &mut labels, &mut deadline, limits)?;
            let scope = self.scope(&node)?;
            inherit(&scope, &mut labels, &mut deadline, limits)?;
            let Some(next) = parent(db, run, &scope, limits)? else {
                return Ok((labels, deadline));
            };
            node = next;
        }
        Err(StoreError::Corrupt)
    }
    fn scope(&self, node: &StoredRecord) -> Result<StoredRecord, StoreError> {
        let Self {
            db,
            run,
            owner,
            limits,
        } = *self;
        let scope = record(
            db,
            run,
            RecordFamily::Scope,
            text(&node.payload, "scope_instance_id")?,
            limits,
        )?;
        if scope.final_record || text(&scope.payload, "status")? != "active" {
            return Err(StoreError::Fenced);
        }
        if text(&scope.payload, "principal")? != owner.host().principal() {
            return Err(StoreError::Fenced);
        }
        Ok(scope)
    }
}
fn visit(node: &StoredRecord, seen: &mut BTreeSet<String>) -> Result<(), StoreError> {
    if !seen.insert(node.key.id.clone()) || node.final_record {
        return Err(StoreError::Corrupt);
    }
    if text(&node.payload, "status")? != "active" {
        return Err(StoreError::Fenced);
    }
    Ok(())
}
fn inherit(
    record: &StoredRecord,
    labels: &mut SecurityLabels,
    deadline: &mut i64,
    limits: &Limits,
) -> Result<(), StoreError> {
    *deadline = (*deadline).min(number(&record.payload, "deadline_ms")?);
    *labels = labels
        .union(&protection(&record.payload, limits)?, limits)
        .map_err(StoreError::invalid)?;
    Ok(())
}
fn check_identity(
    attempt: &StoredRecord,
    node: &StoredRecord,
    origin: &McpOperationOrigin,
    limits: &Limits,
) -> Result<(), StoreError> {
    let invocation: InvocationId = text(&attempt.payload, "invocation_id")?
        .parse()
        .map_err(StoreError::corrupt)?;
    let number = u64::try_from(number(&attempt.payload, "number")?).map_err(StoreError::corrupt)?;
    if attempt.final_record
        || node.final_record
        || invocation != origin.invocation_id
        || AttemptId::new(invocation, number, limits).map_err(StoreError::corrupt)?
            != origin.attempt_id
    {
        return Err(StoreError::Fenced);
    }
    Ok(())
}
fn check_live(
    attempt: &StoredRecord,
    node: &StoredRecord,
    owner: &McpOwner,
) -> Result<(), StoreError> {
    if text(&attempt.payload, "dispatch_state")? != "possibly_sent"
        || text(&node.payload, "status")? != "active"
        || number(&attempt.payload, "owner_fence")? != owner.generation()
    {
        return Err(StoreError::Fenced);
    }
    Ok(())
}
fn initial(
    node: &StoredRecord,
    attempt: &StoredRecord,
    mut labels: SecurityLabels,
    mut deadline: i64,
    limits: &Limits,
) -> Bounds {
    inherit(node, &mut labels, &mut deadline, limits)?;
    if let Some(protected) = map(&attempt.payload)?.get("result_labels") {
        labels = labels
            .union(
                &SecurityLabels::from_value(protected, limits).map_err(StoreError::corrupt)?,
                limits,
            )
            .map_err(StoreError::invalid)?;
    }
    Ok((labels, deadline))
}
