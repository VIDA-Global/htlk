//! Speculate only local decisions and flush before external work.
use super::schedule::Tick;
use super::*;
use crate::execution::control;

impl Tick<'_> {
    pub(super) async fn batch_local(
        &self,
        scope: &ScopeState,
        first: usize,
    ) -> Result<Option<bool>, RuntimeError> {
        // Keep the nested planner off the enclosing wake future. Inlining
        // its full layout exceeds the compiler depth limit with PostgreSQL.
        let planner = Box::pin(self.plan(scope, first));
        let draft = PureDraft {
            max_bytes: self.runtime.options.max_draft_bytes,
            ..Default::default()
        };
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
        self.publish(scope, draft).await?;
        Ok(Some(true))
    }

    async fn publish(&self, scope: &ScopeState, draft: PureDraft) -> Result<(), RuntimeError> {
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
        let deadline = number(&scope.record.payload, "deadline_ms")?;
        let hint = draft
            .steps
            .iter()
            .filter_map(|step| control::earliest(&step.writes))
            .min();
        let retained = working::with(|_| draft.steps.iter().map(scheduling_writes).collect());
        processing::check()?;
        let end = runtime
            .store
            .commit_pure_batch(
                lease,
                crate::store::PureBatch {
                    sequence,
                    observed,
                    deadline,
                    steps: draft.steps,
                    blobs: draft.blobs,
                },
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
        Ok(())
    }

    async fn plan(&self, original: &ScopeState, first: usize) -> Result<(), RuntimeError> {
        let nodes = &original.definition.fields().nodes;
        // Most probes stop on a blocked input or flush an active evaluation.
        // Copy the invocation map only if a proposal changes a later probe.
        let mut scope = std::borrow::Cow::Borrowed(original);
        for step in 0..self.pure_batch_steps {
            // Do not start another speculative decision on an expired grant.
            // Publication rechecks the same deadline after planning.
            processing::check()?;
            // The unbatched reducer starts its scan again after each decision.
            // Later guards must observe an earlier sibling's proposed disposition.
            let candidates = if step == 0 {
                &nodes[first..=first]
            } else {
                nodes
            };
            if !self.draft_one(&mut scope, candidates).await? {
                break;
            }
        }
        Ok(())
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
            // A draft can change dependencies, so use the committed waiting
            // index only before the first decision (checked by the caller).
            let pending =
                InvocationCheckpoint::parse(record, &self.runtime.config.limits)?.is_pending();
            if !pending {
                return self.flush_active(scope, node, record).await;
            }
            if admit(self.runtime, self.lease, scope, node, record).await? {
                let proposed = PURE_DRAFT.with(|draft| draft.borrow().record(&record.key));
                if let Some(record) = proposed {
                    scope.to_mut().nodes.insert(node.id().clone(), record);
                }
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn flush_active(
        &self,
        scope: &ScopeState,
        node: &Node,
        record: &StoredRecord,
    ) -> Result<bool, RuntimeError> {
        // Flush before any external/control operation and before
        // another decision could read newly produced artifact bytes.
        if matches!(node.fields().operation, Operation::Eval(_)) {
            operate(self.runtime, self.lease, scope, node, record).await?;
        }
        Ok(false)
    }
}
