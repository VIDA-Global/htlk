//! Speculate only local decisions and flush before external work.
use super::schedule::Tick;
use super::*;
use crate::execution::control;
use std::time::{Duration, Instant};

// Yield between decisions even on a fully resident graph. Never interrupt an
// individual pure evaluation; its own evaluator budgets remain authoritative.
const SLICE: Duration = Duration::from_millis(100);

impl Tick<'_> {
    pub(super) async fn lifecycle_batch(&self, scope: &ScopeState) -> Result<bool, RuntimeError> {
        if self.pure_batch_steps <= 1 {
            return Ok(false);
        }
        Ok(self.batch_local(scope, 0).await? == Some(true))
    }

    pub(super) async fn batch_local(
        &self,
        scope: &ScopeState,
        first: usize,
    ) -> Result<Option<bool>, RuntimeError> {
        let Some(draft) = self.begin_draft().await? else {
            return Ok(None);
        };
        let mut plan =
            std::pin::pin!(PURE_DRAFT.scope(draft.into(), Box::pin(self.plan(scope, first))));
        let result = plan.as_mut().await;
        let draft = plan.as_mut().take_value().ok_or_else(err)?.into_inner();
        processing::check_proposal()?;
        if draft.oversize {
            return Ok(None);
        }
        if !draft.barrier {
            result?;
        }
        if draft.steps.is_empty() {
            return Ok(Some(false));
        }
        self.publish(scope, draft).await?;
        Ok(Some(true))
    }

    async fn begin_draft(&self) -> Result<Option<PureDraft>, RuntimeError> {
        processing::check_proposal()?;
        if self.runtime.processing.is_some() || processing::deadline().is_some() {
            return Ok(None);
        }
        let budget = self
            .runtime
            .options
            .max_draft_bytes
            .min(self.runtime.config.limits.max_document_bytes);
        let Some(guards) = self
            .runtime
            .store
            .guard_keys(self.lease.run_id(), budget / 4)
            .await?
        else {
            return Ok(None);
        };
        let index_bytes = guards.iter().map(|id| id.len() + 96).sum::<usize>();
        Ok(Some(PureDraft {
            // The publication checks this header's sequence under the lease.
            root: Some(self.root),
            observed: self.now,
            guards,
            max_bytes: budget - index_bytes,
            ..Default::default()
        }))
    }

    async fn publish(&self, scope: &ScopeState, draft: PureDraft) -> Result<(), RuntimeError> {
        let Self {
            runtime, lease, sequence, ..
        } = *self;
        let observed = runtime.clock.now_ms()?.max(draft.observed);
        let delta = working::with(|_| draft.steps.iter().map(working::scheduling_writes).collect());
        let deadline = number(&scope.record.payload, "deadline_ms")?;
        let hint = draft
            .steps
            .iter()
            .filter_map(|step| control::earliest(&step.writes))
            .min();
        processing::check_proposal()?;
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
        if let Some(delta) = delta {
            working::with(|set| {
                set.accepted(sequence, end, delta, &runtime.config.limits);
                set.note_deadline(hint);
            });
        }
        Ok(())
    }

    pub(super) async fn plan(
        &self,
        original: &ScopeState,
        first: usize,
    ) -> Result<(), RuntimeError> {
        let nodes = &original.definition.fields().nodes;
        let mut scope = original.clone();
        let start = Instant::now();
        for step in 0..self.pure_batch_steps.min(8) {
            if !self.within_slice(&scope, step, start).await? {
                break;
            }
            if let Some(changed) = self.lifecycle(&mut scope).await? {
                if changed {
                    continue;
                }
                break;
            }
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

    async fn lifecycle(&self, scope: &mut ScopeState) -> Result<Option<bool>, RuntimeError> {
        if PURE_DRAFT.with(|d| d.borrow().root.is_none()) {
            return Ok(None);
        }
        if !instantiated(scope)? {
            self.instantiate(scope).await?;
            instantiate_private(scope)?;
            return Ok(Some(true));
        }
        if scope.nodes.values().all(|node| node.final_record) {
            return self.settle(scope).await.map(Some);
        }
        Ok(None)
    }

    async fn settle(&self, scope: &ScopeState) -> Result<bool, RuntimeError> {
        // Loop closure can open another scope. Keep it outside the draft.
        if map(&scope.record.payload)?.get("loop_invocation").is_some() {
            return Ok(false);
        }
        let changed = close_scope(self.runtime, self.lease, scope).await?;
        // Guard settlement may require another pass; a final write ends it.
        Ok(changed
            && PURE_DRAFT.with(|d| {
                d.borrow()
                    .record(&scope.record.key)
                    .is_none_or(|r| !r.final_record)
            }))
    }

    async fn within_slice(
        &self,
        scope: &ScopeState,
        step: usize,
        start: Instant,
    ) -> Result<bool, RuntimeError> {
        processing::check_proposal()?;
        if step > 0 && start.elapsed() >= SLICE {
            return Ok(false);
        }
        let now = decision_time(self.runtime).await?;
        if due(&scope.record.payload, now)? {
            return Err(StoreError::Deadline(FailureCode::Timeout).into());
        }
        Ok(true)
    }

    async fn draft_one(
        &self,
        scope: &mut ScopeState,
        candidates: &[Node],
    ) -> Result<bool, RuntimeError> {
        for node in candidates {
            let record = scope.nodes.get(node.id()).ok_or_else(err)?;
            if record.final_record {
                continue;
            }
            let now = PURE_DRAFT.with(|draft| draft.borrow().observed);
            if due(&record.payload, now)? {
                return Ok(false);
            }
            // A draft can change dependencies, so use the committed waiting
            // index only before the first decision (checked by the caller).
            let Some(changed) = self.local_decision(scope, node, record).await? else {
                return Ok(false);
            };
            if changed {
                let proposed = PURE_DRAFT.with(|draft| draft.borrow().record(&record.key));
                scope
                    .nodes
                    .extend(proposed.map(|record| (node.id().clone(), record)));
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn local_decision(
        &self,
        scope: &ScopeState,
        node: &Node,
        record: &StoredRecord,
    ) -> Result<Option<bool>, RuntimeError> {
        if InvocationCheckpoint::parse(record, &self.runtime.config.limits)?.is_pending() {
            return admit(self.runtime, self.lease, scope, node, record)
                .await
                .map(Some);
        }
        if matches!(node.fields().operation, Operation::Eval(_)) {
            return operate(self.runtime, self.lease, scope, node, record)
                .await
                .map(Some);
        }
        Ok(None)
    }
}

fn instantiated(scope: &ScopeState) -> Result<bool, RuntimeError> {
    Ok(map(&scope.record.payload)?.get("children_instantiated") == Some(&Value::Bool(true)))
}

fn instantiate_private(scope: &mut ScopeState) -> Result<(), RuntimeError> {
    PURE_DRAFT.with(|cell| {
        let draft = cell.borrow();
        scope.record = draft.record(&scope.record.key).ok_or_else(err)?;
        for write in &draft.steps.last().ok_or_else(err)?.writes {
            if write.key.family == RecordFamily::Invocation {
                let record = draft.record(&write.key).ok_or_else(err)?;
                let id = string(&record.payload, "local_id")?
                    .parse()
                    .map_err(RuntimeError::invariant)?;
                scope.nodes.insert(id, record);
            }
        }
        Ok(())
    })
}
