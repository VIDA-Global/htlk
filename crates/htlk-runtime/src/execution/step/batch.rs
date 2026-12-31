//! Speculate only local decisions and flush before external work.
use super::schedule::Tick;
use super::*;
use crate::execution::control;

#[derive(Clone, Copy)]
pub(super) enum Start {
    Instantiate,
    Node(usize),
    Close,
}

impl Tick<'_> {
    fn within_slice(&self) -> bool {
        self.started.elapsed() < self.runtime.tuning.batch_slice
    }

    pub(super) async fn batch_local(
        &self,
        scope: &ScopeState,
        first: usize,
    ) -> Result<Option<bool>, RuntimeError> {
        self.batch_from(scope, Start::Node(first)).await
    }

    pub(super) async fn batch_from(
        &self,
        scope: &ScopeState,
        first: Start,
    ) -> Result<Option<bool>, RuntimeError> {
        // Keep the nested planner off the enclosing wake future. Inlining
        // its full layout exceeds the compiler depth limit with PostgreSQL.
        let planner = Box::pin(self.plan_local(scope, first));
        let draft = PureDraft::new(self.runtime);
        let mut plan = std::pin::pin!(PURE_DRAFT.scope(draft.into(), planner));
        let result = plan.as_mut().await;
        let draft = plan.as_mut().take_value().ok_or_else(err)?.into_inner();
        if draft.oversize {
            return Ok(None);
        }
        result?;
        if draft.steps.is_empty() {
            return Ok(Some(false));
        }
        self.publish_local(scope, draft).await?;
        Ok(Some(true))
    }

    async fn publish_local(
        &self,
        scope: &ScopeState,
        draft: PureDraft,
    ) -> Result<(), RuntimeError> {
        let remaining = self.pure_batch_steps.saturating_sub(draft.steps.len());
        let split = draft.needs_visibility;
        let end = self
            .publish(number(&scope.record.payload, "deadline_ms")?, draft)
            .await?;
        if split && remaining > 0 && processing::can_continue() {
            Box::pin(self.continue_local(end, remaining)).await?;
        }
        processing::published_local();
        Ok(())
    }

    // Never hold the transaction across a visibility boundary. Recheck the
    // durable sequence, clock and stop signal before drafting the next prefix.
    // Only confirmed commits consume the remaining decision allowance.
    async fn continue_local(&self, mut end: i64, mut left: usize) -> Result<(), RuntimeError> {
        for _ in 0..3 {
            let Some(next) = self.continuation(end, left).await? else {
                break;
            };
            let Some(draft) = next.next_prefix().await? else {
                break;
            };
            left = left.checked_sub(draft.steps.len()).ok_or_else(err)?;
            let split = draft.needs_visibility;
            end = next
                .publish(draft.scope_deadline.ok_or_else(err)?, draft)
                .await?;
            if !split {
                break;
            }
        }
        Ok(())
    }

    async fn continuation(&self, end: i64, left: usize) -> Result<Option<Tick<'_>>, RuntimeError> {
        if left == 0
            || !self.within_slice()
            || !processing::can_continue()
            || working::with(|set| set.scopes_complete && set.sequence == end) != Some(true)
        {
            return Ok(None);
        }
        let page = self
            .runtime
            .store
            .scheduling_page(self.lease.run_id(), self.runtime.clock.now_ms()?, Some(end))
            .await?;
        if page.header.sequence != end || page.header.status.is_terminal() {
            return Ok(None);
        }
        let next = Tick {
            sequence: end,
            now: page.now,
            pure_batch_steps: left,
            ..*self
        };
        Ok(Some(next))
    }

    async fn next_prefix(&self) -> Result<Option<PureDraft>, RuntimeError> {
        let draft = PureDraft::new(self.runtime);
        let mut plan = std::pin::pin!(PURE_DRAFT.scope(draft.into(), async {
            if self.resume_draft().await? {
                self.plan_more().await?;
            }
            Ok::<_, RuntimeError>(())
        }));
        let result = plan.as_mut().await;
        let draft = plan.as_mut().take_value().ok_or_else(err)?.into_inner();
        if draft.oversize || !processing::can_continue() {
            return Ok(None);
        }
        result?;
        if draft.steps.is_empty() {
            return Ok(None);
        }
        Ok(Some(draft))
    }

    async fn publish(&self, original_deadline: i64, draft: PureDraft) -> Result<i64, RuntimeError> {
        let Self {
            runtime, lease, sequence, ..
        } = *self;
        let observed = runtime.clock.now_ms()?.max(
            draft
                .steps
                .iter()
                .map(|step| step.context.timestamp_ms)
                .max()
                .ok_or_else(err)?,
        );

        let deadline = draft
            .scope_deadline
            .map_or(original_deadline, |d| d.min(original_deadline));
        let hint = draft
            .steps
            .iter()
            .filter_map(|step| control::earliest(&step.writes))
            .min();
        let retained = working::with(|_| draft.steps.iter().map(scheduling_writes).collect());
        processing::check_proposal()?;
        let end = runtime
            .store
            .commit_metered_batch(
                lease,
                crate::store::PureBatch {
                    sequence,
                    observed,
                    deadline,
                    steps: draft.steps,
                    blobs: draft.blobs,
                },
                processing::deadline(),
            )
            .await?;
        // Only install after successful fenced publication. A concurrent
        // external write still forces a reload at the next scheduling page.
        working::with(|set| {
            if let Some(writes) = retained {
                set.committed_batch(sequence, end, writes, &runtime.config.limits);
            }
            set.note_deadline(hint);
        });
        Ok(end)
    }

    async fn plan_local(&self, original: &ScopeState, first: Start) -> Result<(), RuntimeError> {
        match first {
            Start::Instantiate => self.plan(original, None).await?,
            Start::Node(index) => self.plan(original, Some(index)).await?,
            Start::Close => {
                processing::check_proposal()?;
                close_scope(self.runtime, self.lease, original).await?;
            },
        }
        self.plan_more().await
    }

    async fn plan_more(&self) -> Result<(), RuntimeError> {
        // An opening must reach the inspection feed before a child can
        // settle. A commit only exposes the last revision of each key.
        // Resume in canonical order after changing the runnable set. New
        // scopes may advance locally but cannot settle in this publication.
        // Without a complete working set, yield to the durable scheduler.
        while PURE_DRAFT.with(|d| {
            let draft = d.borrow();
            draft.steps.len() < self.pure_batch_steps
                && draft.steps.last().is_some_and(|step| {
                    let cmd = &step.context.command_id;
                    cmd.starts_with("scope-guards:")
                        || cmd.starts_with("open-scope:")
                        || cmd.starts_with("iteration-guards:")
                        || cmd.starts_with("scope-succeed:")
                        || cmd.starts_with("iteration-close:")
                })
        }) {
            processing::check_proposal()?;
            if !self.resume_draft().await? {
                break;
            }
        }
        Ok(())
    }

    async fn resume_draft(&self) -> Result<bool, RuntimeError> {
        if !self.within_slice() {
            return Ok(false);
        }
        let Some(mut scopes) = working::with(|set| {
            (set.scopes_complete && set.sequence == self.sequence).then(|| set.active_scopes())
        })
        .flatten() else {
            return Ok(false);
        };
        let start = Self::overlay_scopes(&mut scopes)?;
        for (_, record) in scopes {
            if map(&record.payload)?.get("status") == Some(&Value::Text("pending".into())) {
                continue;
            }
            if let Some(changed) = self.resume_scope(record, start).await? {
                return Ok(changed);
            }
        }
        Ok(false)
    }

    async fn resume_scope(
        &self,
        record: StoredRecord,
        start: usize,
    ) -> Result<Option<bool>, RuntimeError> {
        let deadline = number(&record.payload, "deadline_ms")?;
        if self.now >= deadline {
            return Ok(Some(false));
        }
        let id = record.key.id.parse().map_err(RuntimeError::invariant)?;
        let scope = self.load(record, id).await?;
        if !map(&scope.record.payload)?
            .get("children_instantiated")
            .is_some_and(|v| *v == Value::Bool(true))
        {
            self.plan(&scope, None).await?;
            return Ok(Some(Self::advanced(start, deadline)));
        }
        if scope.nodes.values().all(|n| n.final_record) {
            close_scope(self.runtime, self.lease, &scope).await?;
            return Ok(Some(Self::advanced(start, deadline)));
        }
        self.resume_nodes(&scope, start, deadline).await
    }

    fn overlay_scopes(scopes: &mut BTreeMap<String, StoredRecord>) -> Result<usize, RuntimeError> {
        PURE_DRAFT.with(|d| {
            let draft = d.borrow();
            for w in draft
                .steps
                .iter()
                .flat_map(|s| &s.writes)
                .filter(|w| w.key.family == RecordFamily::Scope)
            {
                if w.final_record {
                    scopes.remove(&w.key.id);
                } else {
                    scopes.insert(
                        w.key.id.clone(),
                        StoredRecord {
                            key: w.key.clone(),
                            revision: w
                                .expected_revision
                                .unwrap_or(0)
                                .checked_add(1)
                                .ok_or_else(err)?,
                            final_record: false,
                            payload: w.payload.clone(),
                        },
                    );
                }
            }
            Ok::<_, RuntimeError>(draft.steps.len())
        })
    }

    async fn resume_nodes(
        &self,
        scope: &ScopeState,
        start: usize,
        deadline: i64,
    ) -> Result<Option<bool>, RuntimeError> {
        for (i, node) in scope.definition.fields().nodes.iter().enumerate() {
            let r = scope.nodes.get(node.id()).ok_or_else(err)?;
            if r.final_record {
                continue;
            }
            if due(&r.payload, self.now)? {
                return Ok(Some(false));
            }
            if !Self::can_resume(
                node,
                InvocationCheckpoint::parse(r, &self.runtime.config.limits)?,
            ) {
                return Ok(Some(false));
            }
            self.plan(scope, Some(i)).await?;
            if Self::advanced(start, deadline) {
                return Ok(Some(true));
            }
        }
        Ok(None)
    }

    fn can_resume(node: &Node, checkpoint: InvocationCheckpoint<'_>) -> bool {
        checkpoint.is_pending()
            || matches!(
                node.fields().operation,
                Operation::Eval(_) | Operation::Scope(_) | Operation::Loop { .. }
            )
    }

    fn advanced(before: usize, deadline: i64) -> bool {
        PURE_DRAFT.with(|d| {
            let mut d = d.borrow_mut();
            if d.steps.len() == before {
                return false;
            }
            d.scope_deadline = Some(d.scope_deadline.unwrap_or(deadline).min(deadline));
            true
        })
    }

    async fn plan(&self, original: &ScopeState, first: Option<usize>) -> Result<(), RuntimeError> {
        let offset = PURE_DRAFT.with(|d| d.borrow().steps.len());
        let nodes = &original.definition.fields().nodes;
        // Most probes stop on a blocked input.
        // Copy the invocation map only if a proposal changes a later probe.
        let mut scope = std::borrow::Cow::Borrowed(original);
        if first.is_none() {
            processing::check_proposal()?;
            self.instantiate(original).await?;
            Self::install_nodes(scope.to_mut(), nodes, offset)?;
        }
        self.plan_nodes(&mut scope, nodes, first, offset).await
    }

    async fn plan_nodes(
        &self,
        scope: &mut std::borrow::Cow<'_, ScopeState>,
        nodes: &[Node],
        first: Option<usize>,
        offset: usize,
    ) -> Result<(), RuntimeError> {
        for step in usize::from(first.is_none())..self.pure_batch_steps.saturating_sub(offset) {
            if step + offset > 0 && !self.within_slice() {
                break;
            }
            // Do not start another speculative decision on an expired grant.
            // Publication rechecks the same deadline after planning.
            processing::check_proposal()?;
            // The unbatched reducer starts its scan again after each decision.
            // Later guards must observe an earlier sibling's proposed disposition.
            let candidates = if let (0, Some(index)) = (step, first) {
                &nodes[index..=index]
            } else {
                nodes
            };
            if scope.nodes.values().all(|r| r.final_record) {
                // Terminal status and control actions remain separate.
                close_scope(self.runtime, self.lease, scope).await?;
                break;
            }
            if !self.draft_one(scope, candidates).await? {
                break;
            }
        }
        Ok(())
    }

    fn install_nodes(
        local: &mut ScopeState,
        nodes: &[Node],
        offset: usize,
    ) -> Result<(), RuntimeError> {
        // Use exactly the invocation records proposed by instantiate.
        // No child dispatch can run until its scope is published.

        PURE_DRAFT.with(|draft| -> Result<(), RuntimeError> {
            let draft = draft.borrow();
            local.record = draft.record(&local.record.key).ok_or_else(err)?;
            let writes = &draft.steps.get(offset).ok_or_else(err)?.writes;
            for (node, write) in nodes.iter().zip(writes) {
                if write.key.family != RecordFamily::Invocation || write.expected_revision.is_some()
                {
                    return Err(err());
                }
                local.nodes.insert(
                    node.id().clone(),
                    StoredRecord {
                        key: write.key.clone(),
                        revision: 1,
                        final_record: write.final_record,
                        payload: write.payload.clone(),
                    },
                );
            }
            Ok(())
        })
    }

    async fn draft_one(
        &self,
        scope: &mut std::borrow::Cow<'_, ScopeState>,
        candidates: &[Node],
    ) -> Result<bool, RuntimeError> {
        for node in candidates {
            let record = scope.nodes.get(node.id()).ok_or_else(err)?;
            if record.final_record {
                continue;
            }
            if due(&record.payload, self.now)? {
                return Ok(false);
            }
            let Some(changed) = self.propose_node(scope, node, record).await? else {
                return Ok(false);
            };
            if changed {
                // Opening a child changes the ordered set of runnable scopes.
                // Restart scheduling before choosing the next operation.
                if PURE_DRAFT.with(|draft| {
                    draft.borrow().steps.last().is_some_and(|step| {
                        step.writes
                            .iter()
                            .any(|w| w.key.family == RecordFamily::Scope)
                    })
                }) {
                    return Ok(false);
                }
                let proposed = PURE_DRAFT.with(|draft| draft.borrow().record(&record.key));
                if let Some(record) = proposed {
                    scope.to_mut().nodes.insert(node.id().clone(), record);
                }
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn propose_node(
        &self,
        scope: &ScopeState,
        node: &Node,
        record: &StoredRecord,
    ) -> Result<Option<bool>, RuntimeError> {
        // A draft can change dependencies, so use the committed waiting
        // index only before the first decision (checked by the caller).
        let pending =
            InvocationCheckpoint::parse(record, &self.runtime.config.limits)?.is_pending();
        let changed = if pending {
            admit(self.runtime, self.lease, scope, node, record).await?
        } else {
            match node.fields().operation {
                Operation::Eval(_) => {
                    if !operate(self.runtime, self.lease, scope, node, record, None).await? {
                        return Ok(None);
                    }
                    true
                },
                Operation::Scope(_) | Operation::Loop { .. } => {
                    // A blocked child cannot change within this draft. The
                    // ordinary reducer keeps scanning its siblings too.
                    // A newly opened child requires a new traversal.
                    crate::execution::composite::operate(
                        self.runtime,
                        self.lease,
                        scope,
                        node,
                        record,
                    )
                    .await?
                },
                // Inspection, dispatch and waits require committed state.
                _ => return Ok(None),
            }
        };
        Ok(Some(changed))
    }
}

/// Keep the response itself independently recoverable. Publish only a complete
/// successful tail. On any other shape the caller commits just the release,
/// leaving failure, retry and recovery to the ordinary state machine.
pub(in crate::execution) async fn fold_response(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    sequence: i64,
    tail: impl Future<Output = Result<bool, RuntimeError>>,
) -> Result<bool, RuntimeError> {
    let started = std::time::Instant::now();
    if runtime.tuning.batch_slice.is_zero() {
        return Ok(false);
    }
    let draft = PureDraft::new(runtime);
    let mut plan = std::pin::pin!(PURE_DRAFT.scope(draft.into(), tail));
    let result = plan.as_mut().await;
    let draft = plan.as_mut().take_value().ok_or_else(err)?.into_inner();
    if !response_tail(&draft, result)? || started.elapsed() >= runtime.tuning.batch_slice {
        return Ok(false);
    }
    let tick = Tick {
        runtime,
        lease,
        sequence,
        now: runtime.clock.now_ms()?,
        pure_batch_steps: 3,
        started,
    };
    tick.publish(number(&scope.record.payload, "deadline_ms")?, draft)
        .await?;
    Ok(true)
}

fn response_tail(
    draft: &PureDraft,
    result: Result<bool, RuntimeError>,
) -> Result<bool, RuntimeError> {
    // Oversize uses a local storage error to unwind speculation. Only a
    // genuine storage failure must stop the caller from publishing a release.
    if draft.oversize {
        return Ok(false);
    }
    match result {
        Err(error @ RuntimeError::Storage(_)) => return Err(error),
        Ok(true) => {},
        _ => return Ok(false),
    }
    let prefixes = ["release:", "normalize:", "succeed:"];
    Ok(draft.steps.len() == prefixes.len()
        && draft
            .steps
            .iter()
            .zip(prefixes)
            .all(|(step, prefix)| step.context.command_id.starts_with(prefix)))
}
