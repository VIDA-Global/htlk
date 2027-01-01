//! Coordinate lease renewal, worker progress and sequence-fenced parking.
use super::*;
#[cfg(all(test, feature = "sqlite"))]
pub(super) mod tests;

impl Coordinator {
    fn wake_deadline(&mut self, ctx: &mut Context<Self>, delay: Duration) {
        let delay = delay.min(
            self.config
                .poll_interval
                .max(self.options.reconciliation_interval),
        );
        let at = Instant::now() + delay;
        if let Some((old_at, handle)) = self.deadline_wake {
            if old_at <= at {
                return;
            }
            ctx.cancel_future(handle);
        }
        let handle = ctx.run_later(delay, |actor, ctx| {
            actor.deadline_wake = None;
            ctx.notify(CheckDeadline);
        });
        self.deadline_wake = Some((at, handle));
    }
}

fn deadline_delay(at: i64, now: i64) -> Duration {
    Duration::from_millis(at.saturating_sub(now).max(0) as u64)
}

impl Actor for Coordinator {
    type Context = Context<Self>;

    fn started(&mut self, ctx: &mut Self::Context) {
        ctx.set_mailbox_capacity(32);
        let runtime = self.runtime.clone();
        let run = self.run.clone();
        let owner = self.owner.clone();
        let now = self.initial_time;
        let expiry = now.saturating_add(self.config.lease_ms);
        ctx.wait(
            async move {
                runtime
                    .store
                    .acquire_inner(&run, owner, now, expiry, Acquisition::Due)
                    .await
            }
            .into_actor(self)
            .map(|result, actor, ctx| match result {
                Ok(lease) => {
                    if actor
                        .runtime
                        .mcp_control
                        .execution(&lease, &actor.stop)
                        .is_err()
                    {
                        ctx.stop();
                        return;
                    }
                    actor.state = CoordinationState::Recovering(lease);
                    ctx.notify(CheckDeadline);
                    ctx.notify(Pulse)
                },
                Err(_) => ctx.stop(),
            }),
        );
        ctx.run_interval(self.config.poll_interval, |_, ctx| ctx.notify(Pulse));
        let renewal_tick = self
            .config
            .poll_interval
            .min(Duration::from_millis(self.config.lease_ms as u64 / 3));
        ctx.run_interval(renewal_tick, |_, ctx| ctx.notify(RenewLease));
    }

    fn stopped(&mut self, _: &mut Self::Context) {
        self.stop.cancel();
        if let Some(parent) = self.parent.upgrade() {
            parent.do_send(Finished(self.run.clone()))
        }
    }
}

impl Handler<CheckDeadline> for Coordinator {
    type Result = ();

    fn handle(&mut self, _: CheckDeadline, ctx: &mut Self::Context) {
        if self.checking {
            return;
        }
        let Some(lease) = self.state.lease().cloned() else {
            return;
        };
        self.checking = true;
        ctx.spawn(
            control::check(self.runtime.clone(), lease, self.deadlines)
                .into_actor(self)
                .map(|result, actor, ctx| {
                    actor.checking = false;
                    let delay = match result {
                        Ok(observed) => {
                            actor.deadlines = Some(observed);
                            let next = observed
                                .next
                                .into_iter()
                                .chain(actor.deadline_hint.take())
                                .min();
                            let now = actor
                                .runtime
                                .clock
                                .now_ms()
                                .unwrap_or(observed.now)
                                .max(observed.now);
                            // The cap reconciles independent writers and clock jumps.
                            let ceiling = actor
                                .config
                                .poll_interval
                                .max(actor.options.reconciliation_interval);
                            next.map_or(ceiling, |at| deadline_delay(at, now))
                        },
                        Err(RuntimeError::Storage(
                            StoreError::Fenced | StoreError::CommitUnknown,
                        )) => {
                            ctx.stop();
                            return;
                        },
                        Err(_) => actor.config.poll_interval,
                    };
                    actor.wake_deadline(ctx, delay);
                }),
        );
    }
}

impl Handler<RenewLease> for Coordinator {
    type Result = ();

    fn handle(&mut self, _: RenewLease, ctx: &mut Self::Context) {
        let Some(lease) = self.state.lease().cloned() else {
            return;
        };
        if !self.renewing
            && self
                .runtime
                .clock
                .now_ms()
                .is_ok_and(|now| now >= self.renew_after)
        {
            self.renewing = true;
            let runtime = self.runtime.clone();
            let duration = self.config.lease_ms;
            ctx.spawn(
                async move {
                    runtime
                        .store
                        .renew_for(&lease, runtime.clock.now_ms()?, duration)
                        .await
                        .map_err(RuntimeError::from)
                }
                .into_actor(self)
                .map(|result, actor, ctx| {
                    actor.renewing = false;
                    actor.renew_after = actor
                        .runtime
                        .clock
                        .now_ms()
                        .unwrap_or(actor.initial_time)
                        .saturating_add(actor.config.lease_ms / 3);
                    if result.is_err() {
                        ctx.stop()
                    }
                }),
            );
        }
    }
}

impl Handler<Pulse> for Coordinator {
    type Result = ();

    fn handle(&mut self, _: Pulse, ctx: &mut Self::Context) {
        if self.busy {
            return;
        }
        if let CoordinationState::Waiting { lease, wake_at } = &self.state {
            if self.runtime.clock.now_ms().is_ok_and(|now| now < *wake_at) {
                return;
            }
            self.state = CoordinationState::Ready(lease.clone());
        }
        let Some(lease) = self.state.lease().cloned() else {
            return;
        };
        self.busy = true;
        ctx.spawn(
            self.workers
                .send(Work {
                    stop: self.stop.clone(),
                    runtime: self.runtime.clone(),
                    lease,
                    recovering: !self.state.is_recovered(),
                    pure_batch_steps: self.config.pure_batch_steps,
                    working: self.working.take(),
                })
                .into_actor(self)
                .map(|result, actor, ctx| {
                    actor.busy = false;
                    let result = result.map(|(result, mut working)| {
                        actor.restore(ctx, &mut working);
                        actor.working = working;
                        result
                    });
                    actor.progress(ctx, result);
                }),
        );
    }
}

impl Coordinator {
    pub(super) fn restore(&mut self, ctx: &mut Context<Self>, working: &mut working::Slot) {
        if let Some(at) = working.as_mut().and_then(|set| set.deadline_hint.take()) {
            if self.checking {
                self.deadline_hint = self.deadline_hint.into_iter().chain(Some(at)).min();
            } else if let Ok(now) = self.runtime.clock.now_ms() {
                self.wake_deadline(ctx, deadline_delay(at, now));
            }
        }
    }

    fn progress(
        &mut self,
        ctx: &mut Context<Self>,
        result: Result<Result<step::Progress, RuntimeError>, MailboxError>,
    ) {
        match result {
            Ok(Ok(step::Progress::Changed)) => {
                self.state.mark_recovered();
                ctx.notify(Pulse)
            },
            Ok(Ok(step::Progress::Blocked)) => {},
            Ok(Ok(step::Progress::Quiescent { sequence, wake_at })) => {
                self.park(ctx, sequence, wake_at);
            },
            Ok(Ok(step::Progress::Terminal)) => ctx.stop(),
            Ok(Err(RuntimeError::Storage(StoreError::Fenced))) => ctx.stop(),
            Ok(Err(RuntimeError::Storage(StoreError::Conflict | StoreError::Terminal))) => {
                ctx.notify(Pulse)
            },
            _ => ctx.stop(),
        }
    }

    fn park(&mut self, ctx: &mut Context<Self>, sequence: i64, wake_at: i64) {
        let runtime = self.runtime.clone();
        let Some(lease) = self.state.lease().cloned() else {
            ctx.stop();
            return;
        };
        ctx.wait(
            async move {
                Ok::<_, RuntimeError>(
                    runtime
                        .store
                        .park_run(&lease, runtime.clock.now_ms()?, sequence, wake_at, false)
                        .await?,
                )
            }
            .into_actor(self)
            .map(move |result, actor, ctx| match result {
                Ok(None) if actor.runtime.processing.is_some() => {
                    // A prepared MCP attempt keeps the fence. Do not spend grants
                    // polling a stable external wait before its next deadline.
                    if let Some(lease) = actor.state.lease().cloned() {
                        actor.state = CoordinationState::Waiting { lease, wake_at };
                        if actor
                            .runtime
                            .observe_quiescence(&actor.run, sequence, wake_at)
                            .is_err()
                        {
                            ctx.stop();
                        }
                    }
                },
                Ok(Some(_))
                | Err(RuntimeError::Storage(StoreError::Fenced | StoreError::CommitUnknown)) => {
                    ctx.stop()
                },
                Err(RuntimeError::Storage(StoreError::Conflict)) => ctx.notify(Pulse),
                _ => {},
            }),
        );
    }
}

impl Handler<Stop> for Coordinator {
    type Result = ();

    fn handle(&mut self, _: Stop, ctx: &mut Self::Context) {
        self.stop.cancel();
        ctx.stop();
    }
}
