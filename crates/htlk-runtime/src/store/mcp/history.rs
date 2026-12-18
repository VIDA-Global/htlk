//! Validate run-linked interactions in bounded pages under one snapshot.
use super::*;

impl SqliteStore {
    pub(crate) async fn run_client_metadata(
        &self,
        run: &RunId,
        invocation: Option<crate::identity::InvocationId>,
        attempt: Option<crate::identity::AttemptId>,
    ) -> Result<(Vec<Digest>, SecurityLabels), StoreError> {
        let (run, limits) = (run.clone(), self.config.limits.clone());
        self.connection
            .call(move |db| run_metadata(db, &run, invocation, attempt, &limits))
            .await
            .map_err(StoreError::from_worker)
    }

    pub(crate) async fn validate_run_mcp_interactions(
        &self,
        run_id: &RunId,
    ) -> Result<(), StoreError> {
        let (run_id, limits, page_size) = (
            run_id.clone(),
            self.config.limits.clone(),
            self.config.max_page_size,
        );
        self.connection.call(move |db| -> Result<_, StoreError> {
            let tx = db.transaction()?;
            let owner = run_owner(&tx, &run_id, &limits)?;
            // Codec limits apply to each retained document, not lifetime history.
            // Validate one record at a time in bounded identity pages, under one
            // snapshot. No request/reply history or identity set accumulates here.
            let mut after = None;
            while let Some(next) = validate_page(&tx, &owner, &limits, after.as_deref(), page_size)? {
                if after.as_ref().is_some_and(|last| last >= &next) {
                    return Err(StoreError::Corrupt);
                }
                after = Some(next);
            }
            let orphan: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM records r WHERE r.run_id=?1 AND r.family='reservation' AND r.record_id LIKE 'client:%' AND NOT EXISTS(SELECT 1 FROM mcp_interactions i WHERE i.owner_key=?2 AND r.record_id='client:'||i.interaction_id))", params![run_id.as_str(), owner.key().to_string()], |row| row.get(0))?;
            if orphan { return Err(StoreError::Corrupt); }
            tx.commit()?;
            Ok(())
        }).await.map_err(StoreError::from_worker)
    }
}

fn run_owner(tx: &Db, run_id: &RunId, limits: &Limits) -> Result<McpOwner, StoreError> {
    let header = load_header(tx, run_id)?;
    let scope: Vec<u8> = tx.query_row(
        "SELECT payload FROM records WHERE run_id=?1 AND family='scope' AND record_id=?2",
        params![run_id.as_str(), header.root_scope.to_string()],
        |row| row.get(0),
    )?;
    let scope = cbor::decode(&scope, limits)?;
    let Value::Text(principal) = field(map(&scope)?, "principal")? else {
        return Err(StoreError::Corrupt);
    };
    let owner = McpOwner::new(
        HostContext::new(principal.clone(), limits).map_err(StoreError::corrupt)?,
        McpOwnerScope::Run(run_id.clone()),
        header.fence,
        limits,
    )
    .map_err(StoreError::corrupt)?;
    Ok(owner)
}

fn validate_page(
    tx: &Db,
    owner: &McpOwner,
    limits: &Limits,
    after: Option<&str>,
    page_size: usize,
) -> Result<Option<String>, StoreError> {
    let mut statement = tx.prepare(page_query(after))?;
    let mut rows = statement.query(params![
        owner.key().to_string(),
        after.unwrap_or_default(),
        page_size as i64
    ])?;
    let mut last = None;
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        let id = key.parse().map_err(StoreError::corrupt)?;
        let record = interaction(tx, owner, id, limits)?.ok_or(StoreError::Corrupt)?;
        run::validate(tx, owner, &record, limits)?;
        last = Some(key);
    }
    Ok(last)
}

fn page_query(after: Option<&str>) -> &'static str {
    // Keep the continuation an indexed range. The first page must also see
    // malformed empty keys, which cannot serve as an exclusive lower bound.
    match after {
        Some(_) => {
            "SELECT interaction_id FROM mcp_interactions WHERE owner_key=?1 AND interaction_id>?2 ORDER BY interaction_id LIMIT ?3"
        },
        None => {
            "SELECT interaction_id FROM mcp_interactions WHERE owner_key=?1 AND interaction_id>=?2 ORDER BY interaction_id LIMIT ?3"
        },
    }
}

pub(in crate::store) fn run_metadata(
    db: &Db,
    run: &RunId,
    invocation: Option<crate::identity::InvocationId>,
    attempt: Option<crate::identity::AttemptId>,
    limits: &Limits,
) -> Result<(Vec<Digest>, SecurityLabels), StoreError> {
    let mut statement = db.prepare("SELECT interaction_id,protection FROM mcp_interactions WHERE origin_run=?1 AND (?2 IS NULL OR origin_invocation=?2) AND (?3 IS NULL OR origin_attempt=?3) ORDER BY interaction_id")?;
    let mut rows = statement.query(params![
        run.as_str(),
        invocation.map(|id| id.to_string()),
        attempt.map(|id| id.to_string())
    ])?;
    let mut ids = Vec::new();
    let mut labels = SecurityLabels::default();
    let mut retained = 0usize;
    while let Some(row) = rows.next()? {
        let bytes = row.get_ref(1)?.as_blob().map_err(StoreError::corrupt)?;
        labels = merge_labels(labels, bytes, &mut retained, limits)?;
        ids.push(
            row.get::<_, String>(0)?
                .parse()
                .map_err(StoreError::corrupt)?,
        );
    }
    Ok((ids, labels))
}

fn merge_labels(
    labels: SecurityLabels,
    bytes: &[u8],
    retained: &mut usize,
    limits: &Limits,
) -> Result<SecurityLabels, StoreError> {
    *retained = retained
        .checked_add(bytes.len() + 128)
        .ok_or(StoreError::Invalid)?;
    if *retained > limits.max_document_bytes {
        return Err(StoreError::Invalid);
    }
    let protection = SecurityLabels::from_value(&cbor::decode(bytes, limits)?, limits)
        .map_err(StoreError::corrupt)?;
    let labels = labels
        .union(&protection, limits)
        .map_err(StoreError::invalid)?;
    Ok(labels)
}
