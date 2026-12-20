//! Cancellation and terminal no-op receipts.
use super::*;

impl Runtime {
    /// Cancels future work/acceptance through the current fenced owner. Cancellation
    /// does not undo already sent effects or replace committed terminal outcomes.
    /// A parked run is validated and stopped without reserving a processing grant.
    /// The host must authorize cancellation independently of execution capacity.
    ///
    /// # Errors
    /// Returns authorization, conflicting key or unavailable current owner.
    pub async fn cancel_run(
        &self,
        context: &HostContext,
        run: &RunId,
        reason: &str,
        idempotency_key: &str,
    ) -> Result<CancelReceipt, RuntimeError> {
        self.policy
            .authorize(context, Authorization::CancelRun { run_id: run })?;
        if idempotency_key.is_empty() {
            return Err(RuntimeError::failure(FailureCode::Input));
        }
        let digest = host_request_digest(
            context.principal(),
            "cancel_run",
            run.as_str(),
            &Value::Text(reason.into()),
            &self.config.limits,
        )
        .map_err(RuntimeError::invalid_input)?;
        let command = Command {
            run: run.clone(),
            context: context.clone(),
            method: "cancel_run".into(),
            target: run.to_string(),
            key: idempotency_key.into(),
            digest,
            operation: Operation::Cancel { reason: reason.into() },
        };
        self.cancel_command(&command, reason).await?;
        Ok(CancelReceipt {
            run_id: run.clone(),
            status: self.store.run_header(run).await?.status,
        })
    }

    async fn cancel_command(&self, command: &Command, reason: &str) -> Result<(), RuntimeError> {
        if recorded(self, command).await?.is_some() {
            return Ok(());
        }
        self.route_cancel(command).await?;
        if recorded(self, command).await?.is_none() {
            self.terminal_cancel(command, reason).await?;
        }
        Ok(())
    }

    async fn route_cancel(&self, command: &Command) -> Result<(), RuntimeError> {
        let run = &command.run;
        if !self.store.run_header(run).await?.status.is_terminal() {
            let result = route(self, command.clone()).await;
            if result.is_err() && !self.store.run_header(run).await?.status.is_terminal() {
                result?;
            }
        }
        Ok(())
    }

    async fn terminal_cancel(&self, command: &Command, reason: &str) -> Result<(), RuntimeError> {
        let run = &command.run;
        let status = self.store.run_header(run).await?.status;
        let response = object([("status", Value::Text(status.as_str().into()))])?;
        let mut write = receipt(self, command, response)?;
        write.payload = replace(&write.payload, [("reason", Value::Text(reason.into()))])?;
        let now = self.store.coordinator_time(self.clock.now_ms()?).await?;
        self.store.terminal_receipt(run, write, now).await?;
        Ok(())
    }
}

pub(super) async fn apply(
    runtime: &Runtime,
    lease: &RunLease,
    command: &Command,
    reason: &str,
) -> Result<Value, RuntimeError> {
    let response = object([("status", Value::Text("cancelled".into()))])?;
    let mut record = receipt(runtime, command, response.clone())?;
    record.payload = replace(&record.payload, [("reason", Value::Text(reason.into()))])?;
    control::stop(
        runtime,
        lease,
        control::Target::Run,
        FailureCode::Cancelled,
        true,
        vec![record],
    )
    .await?;
    Ok(response)
}
