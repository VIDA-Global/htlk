//! Authenticated mutating commands routed to the local fenced transactional owner.
mod approval;
mod cancel;
mod reply;
#[cfg(all(test, feature = "sqlite"))]
mod tests;
mod wake;
use super::{CoordinationState, Coordinator, Supervisor, control, model::*, step};
use crate::store::{StoreError, StoredRecord};
use crate::{
    Authorization, HostContext, Runtime, RuntimeError,
    failure::FailureCode,
    identity::{RunId, WaitId, host_request_digest},
    records::RunStatus,
    store::{RecordFamily, RecordWrite, RunLease},
};
use actix::prelude::*;
use htlk_executable::{
    TypeContext, ValueType,
    cbor::{self, Value},
    digest::Digest,
};
pub(super) use reply::reply_writes;
use std::sync::Arc;

/// Immutable input-wait submission receipt; acceptance is not a policy grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplyReceipt {
    /// Exact addressed wait.
    pub wait_id: WaitId,
    /// Durable reply state, independently of node postcondition.
    pub disposition: String,
}

/// Stable cancellation result; already committed terminal outcomes win.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelReceipt {
    /// Target run.
    pub run_id: RunId,
    /// Immutable result if terminal.
    pub status: RunStatus,
}

#[derive(Clone)]
pub(crate) enum Operation {
    Extend {
        request: super::extension::ExtensionRequest,
    },
    Approval {
        wait: WaitId,
        request: Digest,
        allow: bool,
    },
    Reply {
        wait: WaitId,
        value: Value,
    },
    Cancel {
        reason: String,
    },
}

#[derive(Clone)]
pub(crate) struct Command {
    pub run: RunId,
    pub context: HostContext,
    pub method: String,
    pub target: String,
    pub key: String,
    pub digest: Digest,
    pub operation: Operation,
}

impl Message for Command {
    type Result = Result<Value, RuntimeError>;
}

impl Handler<Command> for Supervisor {
    type Result = ResponseFuture<Result<Value, RuntimeError>>;

    fn handle(&mut self, msg: Command, _: &mut Self::Context) -> Self::Result {
        let actor = self.active.get(&msg.run).cloned();
        let lifetime = self.lifetime.clone();
        Box::pin(async move {
            let _lifetime = lifetime;
            let actor = actor.ok_or_else(|| RuntimeError::failure(FailureCode::Fenced))?;
            actor
                .send(msg)
                .await
                .map_err(|_| RuntimeError::failure(FailureCode::Fenced))?
        })
    }
}

impl Coordinator {
    fn can_resume(&self, waiting: bool, msg: &Command) -> bool {
        waiting && !self.busy && matches!(msg.operation, Operation::Reply { .. })
    }

    fn after_command(
        &mut self,
        ctx: &mut Context<Self>,
        waiting: bool,
        cancel: bool,
        result: &Result<Value, RuntimeError>,
    ) {
        let lost = matches!(
            result,
            Err(RuntimeError::Storage(
                StoreError::Fenced | StoreError::CommitUnknown | StoreError::Terminal
            ))
        );
        if (cancel && result.is_ok()) || (waiting && lost) {
            ctx.stop();
        } else if result.is_ok() {
            if let CoordinationState::Waiting { lease, .. } = &self.state {
                self.state = CoordinationState::Ready(lease.clone());
            }
            ctx.notify(super::Pulse);
        }
    }
}

impl Handler<Command> for Coordinator {
    type Result = AtomicResponse<Self, Result<Value, RuntimeError>>;

    fn handle(&mut self, msg: Command, _: &mut Self::Context) -> Self::Result {
        if !self.state.is_recovered() {
            return AtomicResponse::new(Box::pin(
                async { Err(RuntimeError::failure(FailureCode::Fenced)) }.into_actor(self),
            ));
        }
        let runtime = self.runtime.clone();
        let lease = self.state.lease().cloned();
        let waiting = matches!(self.state, CoordinationState::Waiting { .. });
        let cancel = matches!(msg.operation, Operation::Cancel { .. });
        let stop = self.stop.clone();
        let mut inputs = std::mem::take(&mut self.verified_inputs);
        // A resident waiting coordinator owns its projection exclusively.
        // Keep it out of wake validation and reply authorization. Only the
        // exact adjacent reply receipt can advance it to a new sequence.
        let resume = self.can_resume(waiting, &msg);
        let projection = resume.then(|| self.working.take()).flatten();
        let capacity = self
            .options
            .working
            .records
            .min(self.options.working.bytes / 256);
        AtomicResponse::new(Box::pin(
            async move {
                let work = async move {
                    let result = match lease {
                        None => Err(err()),
                        Some(lease) if waiting && !cancel => {
                            let work = wake::validate_and_apply(runtime, lease.clone(), msg, &stop);
                            inputs.resume(lease, capacity, work).await
                        },
                        Some(lease) if waiting => {
                            wake::validate_and_apply(runtime, lease, msg, &stop).await
                        },
                        Some(lease) => apply(runtime, lease, msg).await,
                    };
                    (result, inputs)
                };
                super::working::detached(projection, work).await
            }
            .into_actor(self)
            .map(move |((result, inputs), mut projection), actor, ctx| {
                if resume && result.is_ok() {
                    actor.restore(ctx, &mut projection);
                    actor.working = projection;
                }
                if result.is_ok() {
                    actor.verified_inputs = inputs;
                }
                actor.after_command(ctx, waiting, cancel, &result);
                result
            }),
        ))
    }
}

struct WakeCommand(Command);

impl Message for WakeCommand {
    type Result = Result<Value, RuntimeError>;
}

fn receipt_key(
    context: &HostContext,
    method: &str,
    target: &str,
    key: &str,
    limits: &cbor::Limits,
) -> Result<String, RuntimeError> {
    Ok(crate::identity::hash(
        "host_receipt",
        &[
            &Value::Text(context.principal().into()),
            &Value::Text(method.into()),
            &Value::Text(target.into()),
            &Value::Text(key.into()),
        ],
        limits,
    )
    .map_err(RuntimeError::invariant)?
    .to_string())
}

pub(super) async fn recorded(
    runtime: &Runtime,
    command: &Command,
) -> Result<Option<Value>, RuntimeError> {
    let id = receipt_key(
        &command.context,
        &command.method,
        &command.target,
        &command.key,
        &runtime.config.limits,
    )?;
    match runtime
        .store
        .record(&command.run, &key(RecordFamily::Reply, id))
        .await
    {
        Ok(record) => {
            validate_receipt(&record, command)?;
            if string(&record.payload, "request_digest")? != command.digest.to_string() {
                return Err(RuntimeError::failure(FailureCode::IdempotencyConflict));
            }
            Ok(Some(field(&record.payload, "response")?.clone()))
        },
        Err(StoreError::Missing) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn validate_receipt(record: &StoredRecord, command: &Command) -> Result<(), RuntimeError> {
    if !record.final_record
        || string(&record.payload, "principal")? != command.context.principal()
        || string(&record.payload, "method")? != command.method
        || string(&record.payload, "target")? != command.target
    {
        return Err(err());
    }
    Ok(())
}

pub(super) fn receipt(
    runtime: &Runtime,
    command: &Command,
    response: Value,
) -> Result<RecordWrite, RuntimeError> {
    Ok(insert(
        RecordFamily::Reply,
        receipt_key(
            &command.context,
            &command.method,
            &command.target,
            &command.key,
            &runtime.config.limits,
        )?,
        object([
            ("request_digest", Value::Text(command.digest.to_string())),
            ("principal", Value::Text(command.context.principal().into())),
            ("method", Value::Text(command.method.clone())),
            ("target", Value::Text(command.target.clone())),
            ("response", response),
        ])?,
        true,
    ))
}

pub(super) async fn route(runtime: &Runtime, command: Command) -> Result<Value, RuntimeError> {
    if let Some(response) = recorded(runtime, &command).await? {
        return Ok(response);
    }
    let address = runtime
        .execution
        .lock()
        .map_err(RuntimeError::invariant)?
        .as_ref()
        .and_then(actix::WeakAddr::upgrade)
        .ok_or_else(|| RuntimeError::failure(FailureCode::Fenced))?;
    let first = address
        .send(command.clone())
        .await
        .map_err(RuntimeError::invariant)?;
    if matches!(&first, Err(error) if error.code() == FailureCode::Fenced) {
        return address
            .send(WakeCommand(command))
            .await
            .map_err(RuntimeError::invariant)?;
    }
    first
}

async fn apply(
    runtime: Arc<Runtime>,
    lease: RunLease,
    command: Command,
) -> Result<Value, RuntimeError> {
    if let Some(response) = recorded(&runtime, &command).await? {
        return Ok(response);
    }
    match &command.operation {
        Operation::Extend { request } => {
            super::extension::install(&runtime, &lease, &command, request).await
        },
        Operation::Approval { wait: id, request, allow } => {
            approval::apply(&runtime, &lease, &command, *id, *request, *allow).await
        },
        Operation::Cancel { reason } => cancel::apply(&runtime, &lease, &command, reason).await,
        Operation::Reply { wait: id, value } => {
            let (response, writes) = reply_writes(&runtime, &lease, &command, *id, value).await?;
            if !writes.is_empty() {
                step::commit(
                    &runtime,
                    &lease,
                    format!("reply:{id}:{}", command.digest),
                    writes,
                    None,
                )
                .await?;
            }
            Ok(response)
        },
    }
}

impl Command {
    async fn retained_wait(&self, runtime: &Runtime) -> Result<Option<ReplyReceipt>, RuntimeError> {
        let Some(response) = recorded(runtime, self).await? else {
            return Ok(None);
        };
        let (wait, expected) = match self.operation {
            Operation::Reply { wait, .. } => (wait, "accepted"),
            Operation::Approval { wait, allow, .. } => (wait, approval::decision(allow)),
            _ => return Err(err()),
        };
        let receipt = ReplyReceipt::decode(wait, &response)?;
        if receipt.disposition != expected {
            return Err(err());
        }
        Ok(Some(receipt))
    }

    async fn route_wait(
        self,
        runtime: &Runtime,
        wait_id: WaitId,
    ) -> Result<ReplyReceipt, RuntimeError> {
        let response = route(runtime, self).await?;
        ReplyReceipt::decode(wait_id, &response)
    }
}

impl ReplyReceipt {
    fn decode(wait_id: WaitId, response: &Value) -> Result<Self, RuntimeError> {
        Ok(Self {
            wait_id,
            disposition: string(response, "disposition")?,
        })
    }
}

async fn expired(runtime: &Runtime, record: &StoredRecord) -> Result<bool, RuntimeError> {
    Ok(runtime
        .store
        .coordinator_time(runtime.clock.now_ms()?)
        .await?
        >= number(&record.payload, "expires_at")?)
}

async fn wait_invocation(
    runtime: &Runtime,
    lease: &RunLease,
    record: &StoredRecord,
) -> Result<StoredRecord, RuntimeError> {
    let invocation = runtime
        .store
        .record(
            lease.run_id(),
            &key(
                RecordFamily::Invocation,
                string(&record.payload, "invocation_id")?,
            ),
        )
        .await?;
    Ok(invocation)
}
