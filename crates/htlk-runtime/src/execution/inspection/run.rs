//! Read a complete authorized run and retry on a concurrent journal advance.
use super::*;

impl Runtime {
    /// Read the outcome without assembling the historical binding, guard,
    /// invocation and scope views. Check the same run protection and open
    /// wait permissions as [`Self::inspect_run`] and fence on journal advance.
    ///
    /// # Errors
    /// Returns denial, unknown run, malformed root or unstable journal.
    pub async fn inspect_outcome(
        &self,
        context: &HostContext,
        run: &RunId,
    ) -> Result<OutcomeView, RuntimeError> {
        for _ in 0..self.tuning.inspection_attempts {
            let header = self.store.run_header(run).await?;
            let labels = self.authorize_inspection(context, run).await?;
            let root = self
                .store
                .record(run, &key(RecordFamily::Scope, header.root_scope))
                .await?;
            self.open_waits(context, run).await?;
            if self.store.run_header(run).await?.sequence == header.sequence {
                return Ok(OutcomeView {
                    outputs: root_outputs(&header, &root)?,
                    failure: optional_failure(&root.payload, &self.config.limits)?,
                    header,
                    labels,
                });
            }
        }
        Err(RuntimeError::failure(FailureCode::Fenced))
    }

    /// Inspect an open wait at an exact journal sequence. A stale sequence
    /// or closed wait yields `None`. Like `inspect_run`, this authorizes the
    /// run and every open boundary. It confers no permission to reply.
    ///
    /// # Errors
    /// Returns denial, an unknown run or malformed boundary evidence.
    pub async fn inspect_open_wait(
        &self,
        context: &HostContext,
        run: &RunId,
        wait: WaitId,
        expected_sequence: i64,
    ) -> Result<Option<WaitView>, RuntimeError> {
        let header = self.store.run_header(run).await?;
        self.authorize_inspection(context, run).await?;
        let waits = self.open_waits(context, run).await?;
        if header.sequence != expected_sequence
            || self.store.run_header(run).await?.sequence != expected_sequence
        {
            return Ok(None);
        }
        Ok(waits.into_iter().find(|w| w.wait_id == wait))
    }

    /// Inspects durable run state under value/control protection. No partial root
    /// output or unauthenticated wait request is exposed.
    ///
    /// # Errors
    /// Returns denial, unknown run or corrupt checkpoint.
    pub async fn inspect_run(
        &self,
        context: &HostContext,
        run: &RunId,
    ) -> Result<RunView, RuntimeError> {
        for _ in 0..self.tuning.inspection_attempts {
            let view = self.inspect_run_snapshot(context, run).await?;
            if self.store.run_header(run).await?.sequence == view.header.sequence {
                return Ok(view);
            }
        }
        Err(RuntimeError::failure(FailureCode::Fenced))
    }

    async fn inspect_run_snapshot(
        &self,
        context: &HostContext,
        run: &RunId,
    ) -> Result<RunView, RuntimeError> {
        let (header, root, reasons, protection) = self.run_summary(context, run).await?;
        let waits = self.open_waits(context, run).await?;
        let blocked = self.blocked_at(run, &header).await?;
        let outputs = root_outputs(&header, &root)?;
        let details = self.run_details(run).await?;
        Ok(RunView {
            header,
            blocked,
            reasons,
            labels: protection,
            outputs,
            waits,
            failure: optional_failure(&root.payload, &self.config.limits)?,
            inputs: field(&root.payload, "inputs")?.clone(),
            usage: details.usage,
            extensions: details.extensions,
            diagnostics: details.diagnostics,
            guards: details.guards,
            bindings: details.bindings,
            scopes: details.scopes,
        })
    }

    async fn run_summary(
        &self,
        context: &HostContext,
        run: &RunId,
    ) -> Result<(RunHeader, StoredRecord, Vec<String>, SecurityLabels), RuntimeError> {
        let header = self.store.run_header(run).await?;
        let root = self
            .store
            .record(run, &key(RecordFamily::Scope, header.root_scope))
            .await?;
        let nodes = self
            .store
            .inspection_records(run, RecordFamily::Invocation, &["status", "reason"])
            .await?;
        let protection = self.authorize_inspection(context, run).await?;
        let reasons = nodes
            .iter()
            .filter_map(|node| map(&node.payload).ok()?.get("reason"))
            .filter_map(|v| {
                if let Value::Text(s) = v {
                    Some(s.clone())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        Ok((header, root, reasons, protection))
    }

    pub(in crate::execution) fn observe_quiescence(
        &self,
        run: &RunId,
        sequence: i64,
        wake_at: i64,
    ) -> Result<(), RuntimeError> {
        let mut observations = self.quiescent.lock().map_err(RuntimeError::invariant)?;
        if observations.len() >= self.options.max_quiescent_runs && !observations.contains_key(run)
        {
            observations.pop_first();
        }
        observations.insert(run.clone(), (sequence, wake_at));
        Ok(())
    }

    async fn authorize_inspection(
        &self,
        context: &HostContext,
        run: &RunId,
    ) -> Result<SecurityLabels, RuntimeError> {
        let protection = self.store.record_protection(run).await?;
        self.policy.authorize(
            context,
            Authorization::InspectRun {
                run_id: run,
                labels: &protection,
            },
        )?;
        Ok(protection)
    }

    async fn blocked_at(&self, run: &RunId, header: &RunHeader) -> Result<bool, RuntimeError> {
        let now = self.clock.now_ms()?.max(header.last_time_ms);
        let observed_blocked = self
            .quiescent
            .lock()
            .map_err(RuntimeError::invariant)?
            .get(run)
            .is_some_and(|(sequence, wake_at)| *sequence == header.sequence && now < *wake_at);
        let blocked = header.status == RunStatus::Running
            && (observed_blocked
                || (header.owner.is_none()
                    && self.store.parked_at(run, header.sequence, now).await?));
        Ok(blocked)
    }

    async fn run_details(&self, run: &RunId) -> Result<Details, RuntimeError> {
        let usage = self
            .store
            .record(run, &key(RecordFamily::Usage, "run"))
            .await?
            .payload;
        let extensions = all(self, run, RecordFamily::Extension)
            .await?
            .into_iter()
            .map(|r| r.payload)
            .collect();
        Ok(Details {
            usage,
            extensions,
            diagnostics: all(self, run, RecordFamily::Observation)
                .await?
                .into_iter()
                .filter(|r| map(&r.payload).is_ok_and(|m| m.get("canonical_path").is_some()))
                .map(|r| DecisionView {
                    id: r.key.id,
                    decision: r.payload,
                })
                .collect(),
            guards: decisions(self.guard_records(run).await?),
            bindings: decisions(self.binding_records(run).await?),
            scopes: self
                .store
                .inspection_records(
                    run,
                    RecordFamily::Scope,
                    &[
                        "origin_executable",
                        "definition_digest",
                        "scope_use",
                        "parent_invocation",
                        "status",
                        "deadline_ms",
                        "iteration",
                        "failure",
                    ],
                )
                .await?
                .iter()
                .map(|r| scope_view(r, &self.config.limits))
                .collect::<Result<Vec<_>, _>>()?,
        })
    }

    pub(super) async fn guard_records(
        &self,
        run: &RunId,
    ) -> Result<Vec<StoredRecord>, RuntimeError> {
        Ok(self
            .store
            .inspection_records(run, RecordFamily::Guard, &["value", "failure", "causes"])
            .await?)
    }

    pub(super) async fn binding_records(
        &self,
        run: &RunId,
    ) -> Result<Vec<StoredRecord>, RuntimeError> {
        Ok(self
            .store
            .inspection_records(
                run,
                RecordFamily::Binding,
                &["state", "artifact_id", "selected_edge", "failures"],
            )
            .await?)
    }
}

struct Details {
    usage: Value,
    extensions: Vec<Value>,
    diagnostics: Vec<DecisionView>,
    guards: Vec<DecisionView>,
    bindings: Vec<DecisionView>,
    scopes: Vec<ScopeView>,
}

fn root_outputs(header: &RunHeader, root: &StoredRecord) -> Result<Option<Value>, RuntimeError> {
    let outputs = if header.status == RunStatus::Succeeded
        && string(&root.payload, "status")? == "succeeded"
    {
        Some(field(&root.payload, "outputs")?.clone())
    } else {
        None
    };
    Ok(outputs)
}

fn scope_view(record: &StoredRecord, limits: &cbor::Limits) -> Result<ScopeView, RuntimeError> {
    Ok(ScopeView {
        scope_instance_id: record.key.id.parse().map_err(RuntimeError::invariant)?,
        origin_executable: digest(&record.payload, "origin_executable")?,
        definition_digest: digest(&record.payload, "definition_digest")?,
        scope_use: use_site(&record.payload)?,
        parent_invocation: optional_id(&record.payload, "parent_invocation")?,
        status: string(&record.payload, "status")?,
        deadline_ms: optional_number(&record.payload, "deadline_ms")?,
        iteration: iteration(&record.payload)?,
        failure: optional_failure(&record.payload, limits)?,
    })
}
