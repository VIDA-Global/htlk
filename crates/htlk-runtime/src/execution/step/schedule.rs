//! One sequence-scoped observation of runnable work and external blockers.
use super::*;
use crate::execution::control;
#[cfg(all(test, feature = "sqlite"))]
mod deadlines;

pub(super) struct Tick<'a> {
    pub runtime: &'a Arc<Runtime>,
    pub lease: &'a RunLease,
    pub now: i64,
    pub sequence: i64,
    pub pure_batch_steps: usize,
    pub started: std::time::Instant,
}

pub(in crate::execution) async fn tick(
    runtime: Arc<Runtime>,
    lease: RunLease,
    pure_batch_steps: usize,
) -> Result<Progress, RuntimeError> {
    tick_observed(
        runtime,
        lease,
        pure_batch_steps,
        #[cfg(all(test, feature = "sqlite"))]
        None,
    )
    .await
}

pub(super) async fn tick_observed(
    runtime: Arc<Runtime>,
    lease: RunLease,
    pure_batch_steps: usize,
    #[cfg(all(test, feature = "sqlite"))] probe: Option<&tests::Probe>,
) -> Result<Progress, RuntimeError> {
    let cached_sequence =
        working::with(|set| set.scopes_complete.then_some(set.sequence)).flatten();
    let page = runtime
        .store
        .scheduling_page(lease.run_id(), runtime.clock.now_ms()?, cached_sequence)
        .await?;
    let header = page.header;
    if header.status.is_terminal() {
        return Ok(Progress::Terminal);
    }

    let tick = Tick {
        runtime: &runtime,
        lease: &lease,
        now: page.now,
        sequence: header.sequence,
        pure_batch_steps,
        started: std::time::Instant::now(),
    };
    let scopes = tick.scopes(cached_sequence, page.scopes).await?;
    let mut wake_at = i64::MAX;
    for record in scopes {
        processing::check()?;
        if tick.advance(record, &mut wake_at).await? {
            return Ok(Progress::Changed);
        }
    }
    tick.external(
        wake_at,
        #[cfg(all(test, feature = "sqlite"))]
        probe,
    )
    .await
}

impl Tick<'_> {
    async fn scopes(
        &self,
        cached_sequence: Option<i64>,
        first: Vec<StoredRecord>,
    ) -> Result<Vec<StoredRecord>, RuntimeError> {
        let Self {
            runtime, lease, sequence, ..
        } = *self;
        working::with(|set| {
            if set.sequence != sequence {
                set.reset(sequence);
            }
        });
        let cached = cached_sequence == Some(sequence);
        let mut scopes = if cached {
            working::with(|set| set.scopes()).unwrap_or_default()
        } else {
            first
        };
        let mut cursor = scopes.last().map(|r| r.key.id.clone());
        while !cached && cursor.is_some() {
            let page = runtime
                .store
                .records(
                    lease.run_id(),
                    RecordFamily::Scope,
                    cursor.as_deref(),
                    runtime.store.config().max_page_size,
                )
                .await?;
            if page.is_empty() {
                break;
            }
            cursor = page.last().map(|r| r.key.id.clone());
            scopes.extend(page);
        }
        if !cached {
            retain(runtime, &scopes);
        }
        Ok(scopes)
    }

    async fn advance(&self, record: StoredRecord, wake_at: &mut i64) -> Result<bool, RuntimeError> {
        if record.final_record
            || map(&record.payload)?.get("status") == Some(&Value::Text("pending".into()))
        {
            return Ok(false);
        }
        let id: ScopeInstanceId = record.key.id.parse().map_err(RuntimeError::invariant)?;
        if let Some(Value::Integer(deadline)) = map(&record.payload)?.get("deadline_ms") {
            *wake_at = (*wake_at).min(*deadline);
        }
        let scope = self.load(record, id).await?;
        self.advance_scope(&scope, wake_at).await
    }

    async fn advance_scope(
        &self,
        scope: &ScopeState,
        wake_at: &mut i64,
    ) -> Result<bool, RuntimeError> {
        processing::check()?;
        if due(&scope.record.payload, self.now)? {
            stop_scope(self.runtime, self.lease, scope, FailureCode::Timeout).await?;
            return Ok(true);
        }
        if !map(&scope.record.payload)?
            .get("children_instantiated")
            .is_some_and(|v| *v == Value::Bool(true))
        {
            return self.start_scope(scope).await;
        }
        self.nodes(scope, wake_at).await
    }

    async fn start_scope(&self, scope: &ScopeState) -> Result<bool, RuntimeError> {
        if self.pure_batch_steps > 1
            && let Some(changed) = self.batch_from(scope, batch::Start::Instantiate).await?
        {
            return Ok(changed);
        }
        self.instantiate(scope).await?;
        Ok(true)
    }

    pub(super) async fn load(
        &self,
        record: StoredRecord,
        id: ScopeInstanceId,
    ) -> Result<ScopeState, RuntimeError> {
        let Self { runtime, lease, .. } = *self;
        let executable = runtime
            .admitted(digest(&record.payload, "origin_executable")?)
            .await?;
        let definition =
            ScopeDefinition::pinned(&executable, digest(&record.payload, "definition_digest")?)?;
        let site = use_site(&record.payload)?;
        let context = self.scope_context(&record)?;
        let mut scope = ScopeState {
            record,
            executable,
            definition,
            site,
            id,
            context,
            nodes: BTreeMap::new(),
        };
        // Instantiation inserts every invocation with an absent-key
        // precondition. An unopened child has no invocation pages to load.
        if map(&scope.record.payload)?.get("children_instantiated") == Some(&Value::Bool(true)) {
            scope.nodes =
                scheduling_invocations(runtime, lease, id, &scope.definition.fields().nodes)
                    .await?;
        }
        Ok(scope)
    }

    fn scope_context(&self, record: &StoredRecord) -> Result<HostContext, RuntimeError> {
        HostContext::new(
            string(&record.payload, "principal")?,
            &self.runtime.config.limits,
        )
    }

    pub(super) async fn instantiate(&self, scope: &ScopeState) -> Result<(), RuntimeError> {
        let Self { runtime, lease, .. } = *self;
        let mut writes = Vec::new();
        for node in &scope.definition.fields().nodes {
            writes.push(initial(runtime, scope, node)?);
        }
        writes.push(update(
            &scope.record,
            replace(
                &scope.record.payload,
                [("children_instantiated", Value::Bool(true))],
            )?,
            false,
        ));
        commit(
            runtime,
            lease,
            format!("instantiate:{}", scope.id),
            writes,
            None,
        )
        .await
    }

    async fn nodes(&self, scope: &ScopeState, wake_at: &mut i64) -> Result<bool, RuntimeError> {
        let definitions = &scope.definition.fields().nodes;
        for (index, definition) in definitions.iter().enumerate() {
            let record = scope.nodes.get(definition.id()).ok_or_else(err)?;
            if record.final_record {
                continue;
            }
            if let Some(Value::Integer(deadline)) = map(&record.payload)?.get("deadline_ms") {
                *wake_at = (*wake_at).min(*deadline);
            }
            if self.node(scope, index, record).await? {
                return Ok(true);
            }
        }
        if scope.nodes.values().all(|node| node.final_record) {
            return self.settle(scope).await;
        }
        Ok(false)
    }

    // An external completion or the previous batch limit may leave only the
    // close runnable. Fall through for control writes, expired deadlines and
    // oversized proposals. Root termination always uses the committed path.
    async fn settle(&self, scope: &ScopeState) -> Result<bool, RuntimeError> {
        if self.pure_batch_steps > 1
            && !matches!(scope.site, ScopeUse::Root)
            && self.batch_from(scope, batch::Start::Close).await? == Some(true)
        {
            return Ok(true);
        }
        close_scope(self.runtime, self.lease, scope).await
    }

    async fn node(
        &self,
        scope: &ScopeState,
        index: usize,
        record: &StoredRecord,
    ) -> Result<bool, RuntimeError> {
        processing::check()?;
        if due(&record.payload, self.now)? {
            self.timeout(record).await?;
            return Ok(true);
        }
        if working::with(|set| set.waiting(&record.key.id)) == Some(true) {
            return Ok(false);
        }
        self.dispatch(scope, index, record).await
    }

    async fn dispatch(
        &self,
        scope: &ScopeState,
        index: usize,
        record: &StoredRecord,
    ) -> Result<bool, RuntimeError> {
        let Self {
            runtime,
            lease,
            pure_batch_steps,
            ..
        } = *self;
        let definition = &scope.definition.fields().nodes[index];
        let pending = InvocationCheckpoint::parse(record, &runtime.config.limits)?.is_pending();
        if pure_batch_steps > 1
            && (pending
                || matches!(
                    definition.fields().operation,
                    Operation::Eval(_) | Operation::Scope(_) | Operation::Loop { .. }
                ))
            && let Some(changed) = self.batch_local(scope, index).await?
        {
            return Ok(changed);
        }
        if pending {
            admit(runtime, lease, scope, definition, record).await
        } else {
            operate(
                runtime,
                lease,
                scope,
                definition,
                record,
                (pure_batch_steps >= 3).then_some(self.sequence),
            )
            .await
        }
    }

    async fn timeout(&self, record: &StoredRecord) -> Result<(), RuntimeError> {
        let Self { runtime, lease, .. } = *self;
        let code = control::node_timeout_code(runtime, lease, record).await?;
        control::stop(
            runtime,
            lease,
            control::Target::Invocation(record.key.id.clone()),
            code,
            false,
            vec![],
        )
        .await
    }

    async fn external(
        &self,
        mut wake_at: i64,
        #[cfg(all(test, feature = "sqlite"))] probe: Option<&tests::Probe>,
    ) -> Result<Progress, RuntimeError> {
        #[cfg(all(test, feature = "sqlite"))]
        if let Some(probe) = probe {
            probe.pause(tests::Stage::BeforeWaitScan).await;
        }
        let waits = self.waits(&mut wake_at).await?;
        #[cfg(all(test, feature = "sqlite"))]
        if let Some(probe) = probe {
            probe.pause(tests::Stage::BeforeInvocationScan).await;
        }
        let retries = self.retries(&mut wake_at).await?;
        #[cfg(all(test, feature = "sqlite"))]
        if let Some(probe) = probe {
            probe.pause(tests::Stage::AfterExternalScans).await;
        }
        self.confirm(waits || retries, wake_at).await
    }

    async fn waits(&self, wake_at: &mut i64) -> Result<bool, RuntimeError> {
        let mut external = false;
        for wait in self
            .runtime
            .store
            .unfinished(self.lease.run_id(), RecordFamily::Wait)
            .await?
        {
            if !wait.final_record && string(&wait.payload, "state")? == "open" {
                external = true;
                *wake_at = (*wake_at).min(number(&wait.payload, "expires_at")?);
            }
        }
        Ok(external)
    }

    async fn retries(&self, wake_at: &mut i64) -> Result<bool, RuntimeError> {
        let mut external = false;
        for invocation in self
            .runtime
            .store
            .unfinished(self.lease.run_id(), RecordFamily::Invocation)
            .await?
        {
            if !invocation.final_record
                && let Some(Value::Integer(due)) = map(&invocation.payload)?.get("retry_at")
                && *due > self.now
            {
                external = true;
                *wake_at = (*wake_at).min(*due);
            }
        }
        Ok(external)
    }

    async fn confirm(&self, external: bool, wake_at: i64) -> Result<Progress, RuntimeError> {
        let Self {
            runtime, lease, sequence, ..
        } = *self;
        // Scope progress and external work are separate, paginated observations. A
        // host reply can close the last wait after its invocation was examined, so
        // validate the sequence only after every read used by the no-progress decision.
        if runtime.store.run_header(lease.run_id()).await?.sequence != sequence {
            return Ok(Progress::Changed);
        }
        if external {
            // A metered worker cannot promise wake validation until the
            // coordinator has parked the run or entered its retained wait.
            if runtime.processing.is_none() {
                runtime.observe_quiescence(lease.run_id(), sequence, wake_at)?;
            }
            return Ok(Progress::Quiescent { sequence, wake_at });
        }
        Err(RuntimeError::failure(FailureCode::Invariant))
    }
}

fn retain(runtime: &Runtime, scopes: &[StoredRecord]) {
    working::with(|set| {
        set.scopes_complete = true;
        for scope in scopes {
            if !set.retain(scope.clone(), &runtime.config.limits) {
                set.scopes_complete = false;
                break;
            }
        }
    });
}

fn initial(
    runtime: &Runtime,
    scope: &ScopeState,
    node: &Node,
) -> Result<RecordWrite, RuntimeError> {
    if scope.nodes.contains_key(node.id()) {
        return Err(err());
    }
    let invocation = InvocationId::new(scope.id, node.id(), &runtime.config.limits)
        .map_err(RuntimeError::invariant)?;
    let payload = object([
        ("record_version", Value::Text("0.1".into())),
        ("scope_instance_id", Value::Text(scope.id.to_string())),
        ("local_id", Value::Text(node.id().to_string())),
        (
            "definition_digest",
            Value::Text(
                node.digest(&runtime.config.limits)
                    .map_err(RuntimeError::invariant)?
                    .to_string(),
            ),
        ),
        (
            "origin_executable",
            Value::Text(scope.executable.fingerprint().to_string()),
        ),
        ("status", Value::Text("pending".into())),
        ("reason", Value::Text("guard".into())),
        ("inputs", Value::Null),
        ("input_checkpoint", Value::Null),
        ("input_hash", Value::Null),
        ("outputs", Value::Null),
        ("failure", Value::Null),
        (
            "influence_labels",
            labels(&scope.record.payload, &runtime.config.limits)?
                .to_value(&runtime.config.limits)?,
        ),
        ("admitted_at_ms", Value::Null),
        ("deadline_ms", Value::Null),
        ("effective_limits", Value::Null),
        ("child_scope", Value::Null),
    ])?;
    Ok(insert(RecordFamily::Invocation, invocation, payload, false))
}

async fn scheduling_invocations(
    runtime: &Runtime,
    lease: &RunLease,
    scope: ScopeInstanceId,
    nodes: &[Node],
) -> Result<BTreeMap<Identifier, StoredRecord>, RuntimeError> {
    let mut records = BTreeMap::new();
    for group in nodes.chunks(
        runtime
            .store
            .config()
            .max_page_size
            .min(runtime.store.options().checkpoint_group_size),
    ) {
        let mut cold = BTreeMap::new();
        for node in group {
            let invocation = InvocationId::new(scope, node.id(), &runtime.config.limits)
                .map_err(RuntimeError::invariant)?;
            let key = key(RecordFamily::Invocation, invocation);
            if let Ok(Some(record)) = PURE_DRAFT.try_with(|draft| draft.borrow().record(&key)) {
                records.insert(node.id().clone(), record);
            } else if let Some(record) = working::with(|set| set.get(&key)).flatten() {
                records.insert(node.id().clone(), record);
            } else {
                cold.insert(key.id, node.id());
            }
        }
        load_cold(runtime, lease, cold, &mut records).await?;
    }
    Ok(records)
}

async fn load_cold(
    runtime: &Runtime,
    lease: &RunLease,
    mut cold: BTreeMap<String, &Identifier>,
    records: &mut BTreeMap<Identifier, StoredRecord>,
) -> Result<(), RuntimeError> {
    if cold.len() > 1
        && let Some(group) = runtime
            .store
            .invocation_group(lease.run_id(), cold.keys().cloned().collect())
            .await?
    {
        for record in group {
            let node = cold.remove(&record.key.id).ok_or_else(err)?;
            working::with(|set| set.retain(record.clone(), &runtime.config.limits));
            records.insert(node.clone(), record);
        }
        return Ok(());
    }
    for (id, node) in cold {
        match scheduling_record(runtime, lease, &key(RecordFamily::Invocation, id)).await {
            Ok(record) => {
                records.insert(node.clone(), record);
            },
            Err(StoreError::Missing) => {},
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
