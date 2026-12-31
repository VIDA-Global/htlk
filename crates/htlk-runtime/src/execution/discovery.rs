//! Discover only selected work, page attached IDs and schedule the next poll.
use super::*;
#[cfg(all(test, feature = "sqlite"))]
mod tests;

struct Discovery {
    runs: Vec<RunId>,
    ready: Vec<(RunId, String, i64)>,
    next: Option<Instant>,
}

async fn discover(
    runtime: Arc<Runtime>,
    room: usize,
    attached: Option<Vec<RunId>>,
    active: Vec<RunId>,
) -> Result<Discovery, RuntimeError> {
    let observed = runtime.clock.now_ms()?;
    let sample = Instant::now();
    let due = runtime
        .store
        .due_runs(observed, room, attached.clone(), active)
        .await?;
    let next = due.next_eligible.and_then(|at| {
        sample.checked_add(Duration::from_millis(at.saturating_sub(due.now) as u64))
    });
    let mut ready = Vec::new();
    for run in due.runs {
        let owner = runtime.store.reserve_run_id().await?;
        ready.push((run, owner.to_string(), due.now));
    }
    Ok(Discovery {
        runs: attached.unwrap_or_default(),
        ready,
        next,
    })
}

impl Handler<Poll> for Supervisor {
    type Result = ();

    fn handle(&mut self, _: Poll, ctx: &mut Self::Context) {
        if self.polling {
            self.hinted = true;
            return;
        }
        if let Some(handle) = self.wake.take() {
            ctx.cancel_future(handle);
        }
        if self.active.len() >= self.config.max_runs {
            return;
        }
        self.polling = true;
        let runtime = self.runtime.clone();
        let cursor = self.cursor.clone();
        let room = self
            .config
            .max_runs
            .saturating_sub(self.active.len())
            .min(runtime.store.config().max_page_size);
        // Page the selected IDs themselves: unrelated store runs cannot starve
        // an attached run, acquire leases or trigger deadline/recovery mutations.
        let attached = (self.config.scope == ExecutionScope::Attached).then(|| {
            let after = cursor.as_ref().map_or(Bound::Unbounded, Bound::Excluded);
            self.attached
                .range((after, Bound::Unbounded))
                .filter(|run| !self.active.contains_key(*run))
                .take(room)
                .cloned()
                .collect::<Vec<_>>()
        });
        let active = if attached.is_none() {
            self.active.keys().cloned().collect()
        } else {
            Vec::new()
        };
        ctx.spawn(
            discover(runtime, room, attached, active)
                .into_actor(self)
                .map(move |result, actor, ctx| actor.discovered(ctx, room, result)),
        );
    }
}

impl Supervisor {
    fn discovered(
        &mut self,
        ctx: &mut Context<Self>,
        room: usize,
        result: Result<Discovery, RuntimeError>,
    ) {
        self.polling = false;
        let mut delay = self.config.poll_interval;
        if let Ok(Discovery { runs, ready, next }) = result {
            self.cursor = (runs.len() == room).then(|| runs.last().cloned()).flatten();
            if let Some(next) = next {
                self.next_eligible = Some(self.next_eligible.map_or(next, |old| old.min(next)));
            }
            if ready.len() < room {
                delay = delay.max(self.options.reconciliation_interval);
            }
            self.start_ready(ctx, ready);
        } else {
            self.cursor = None;
        }
        self.schedule(ctx, delay);
    }

    fn start_ready(&mut self, ctx: &mut Context<Self>, ready: Vec<(RunId, String, i64)>) {
        for (run, owner, now) in ready {
            if self.active.contains_key(&run) || self.active.len() >= self.config.max_runs {
                continue;
            }
            let address = Coordinator {
                _lifetime: self.lifetime.clone(),
                stop: Arc::new(crate::mcp::McpCancellation::linked(&self.stop)),
                runtime: self.runtime.clone(),
                config: self.config.clone(),
                options: self.options.clone(),
                run: run.clone(),
                owner,
                state: CoordinationState::Acquiring,
                busy: false,
                renewing: false,
                workers: self.workers.clone(),
                parent: ctx.address().downgrade(),
                initial_time: now,
                renew_after: now.saturating_add(self.config.lease_ms / 3),
                checking: false,
                deadlines: None,
                deadline_wake: None,
                deadline_hint: None,
                verified_inputs: Default::default(),
                working: Some(working::WorkingSet::new(self.options.working)),
            }
            .start();
            self.active.insert(run, address);
        }
    }

    fn schedule(&mut self, ctx: &mut Context<Self>, mut delay: Duration) {
        let hinted = std::mem::take(&mut self.hinted);
        if self.active.len() >= self.config.max_runs {
            self.cursor = None;
            self.next_eligible = None;
        } else if hinted || self.cursor.is_some() {
            ctx.notify(Poll);
        } else if self.config.scope == ExecutionScope::All || !self.attached.is_empty() {
            if let Some(at) = self.next_eligible.take() {
                delay = delay.min(at.saturating_duration_since(Instant::now()));
            }
            self.wake = Some(ctx.run_later(delay, |actor, ctx| {
                actor.wake = None;
                ctx.notify(Poll);
            }));
        }
    }
}
