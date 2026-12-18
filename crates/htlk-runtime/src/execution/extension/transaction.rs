//! Fence installation against sequence changes and adopt outstanding reservations.
use super::*;
impl Mount<'_> {
    pub(super) async fn install(self) -> Result<Value, RuntimeError> {
        let Attempt {
            runtime,
            lease,
            request,
            ..
        } = *self.attempt;
        let generation = self.previous.generation;
        let response = object([
            (
                "active_fingerprint",
                Value::Text(request.composed_fingerprint.to_string()),
            ),
            ("extension_number", Value::Integer(generation)),
        ])?;
        let mut writes = self.records(response.clone())?;
        writes.extend(
            ancestry_usage(
                runtime,
                lease,
                &self.previous.scope,
                &self.usage,
                self.previous.id,
                self.mount,
            )
            .await?,
        );
        self.artifacts(&mut writes)?;
        if let Some(close) = &request.close_wait {
            writes.extend(self.reply(close).await?);
        }
        writes.push(self.history()?);
        self.commit(writes).await?;
        Ok(response)
    }
    fn artifacts(&self, writes: &mut Vec<RecordWrite>) -> Result<(), RuntimeError> {
        let runtime = self.attempt.runtime;
        for artifact in &self.selection.artifacts {
            let metadata = artifact.metadata_at(self.now)?;
            writes.push(insert(
                RecordFamily::Artifact,
                metadata.artifact_id(),
                metadata.to_value(&runtime.config.limits)?,
                true,
            ));
        }
        Ok(())
    }
    async fn reply(&self, close: &CloseWait) -> Result<Vec<RecordWrite>, RuntimeError> {
        let Attempt {
            runtime,
            lease,
            command,
            ..
        } = *self.attempt;
        if close.idempotency_key.is_empty() {
            return Err(RuntimeError::failure(FailureCode::Input));
        }
        let digest = host_request_digest(
            command.context.principal(),
            "submit_reply",
            &close.wait_id.to_string(),
            &close.value,
            &runtime.config.limits,
        )
        .map_err(|_| invalid())?;
        let reply = Command {
            run: lease.run_id().clone(),
            context: command.context.clone(),
            method: "submit_reply".into(),
            target: close.wait_id.to_string(),
            key: close.idempotency_key.clone(),
            digest,
            operation: HostOperation::Reply {
                wait: close.wait_id,
                value: close.value.clone(),
            },
        };
        let (_, reply_writes) =
            host::reply_writes(runtime, lease, &reply, close.wait_id, &close.value).await?;
        Ok(reply_writes)
    }
    fn history(&self) -> Result<RecordWrite, RuntimeError> {
        let Attempt { header, new, .. } = *self.attempt;
        let Previous { id, generation, .. } = self.previous;
        let mount = self.mount;
        Ok(insert(
            RecordFamily::Extension,
            generation,
            object([
                (
                    "preserved_scope",
                    Value::Text(header.root_scope.to_string()),
                ),
                ("preserved_wrapper", Value::Text(mount.to_string())),
                ("new_root", Value::Text(id.to_string())),
                (
                    "previous_fingerprint",
                    Value::Text(header.fingerprint.to_string()),
                ),
                (
                    "active_fingerprint",
                    Value::Text(new.fingerprint().to_string()),
                ),
            ])?,
            true,
        ))
    }
    async fn commit(self, writes: Vec<RecordWrite>) -> Result<(), RuntimeError> {
        let Attempt {
            runtime,
            lease,
            header,
            request,
            new,
            command,
            ..
        } = *self.attempt;
        let deadline = self.deadline;
        let id = self.previous.id;
        let artifacts = self.selection.artifacts;
        let committed_at = runtime
            .store
            .coordinator_time(runtime.clock.now_ms()?)
            .await?;
        if committed_at >= deadline {
            return Err(RuntimeError::failure(FailureCode::Timeout));
        }
        runtime
            .store
            .commit_with_artifacts(
                lease,
                Transition {
                    context: TransitionContext {
                        command_id: format!("extend:{}", command.digest),
                        actor: command.context.principal().into(),
                        causation: "extend_run".into(),
                        timestamp_ms: committed_at,
                    },
                    writes,
                    next_status: None,
                    root: Some(RootReplacement {
                        fingerprint: new.fingerprint(),
                        root_scope: id,
                    }),
                    expected_fingerprint: Some(request.expected_fingerprint),
                },
                // Usage and outstanding reservations are read separately. An MCP
                // response can change either before we install the new ancestry.
                Some(header.sequence),
                artifacts,
            )
            .await?;
        Ok(())
    }
}
async fn ancestry_usage(
    runtime: &Runtime,
    lease: &RunLease,
    old_scope: &StoredRecord,
    run_usage: &StoredRecord,
    root: ScopeInstanceId,
    mount: InvocationId,
) -> Result<Vec<RecordWrite>, RuntimeError> {
    let root_key = format!("scope:{root}");
    let mount_key = format!("node:{mount}");
    let old_usage = prior_usage(runtime, lease, old_scope).await?;
    let mut writes = vec![
        insert(
            RecordFamily::Usage,
            &root_key,
            run_usage.payload.clone(),
            false,
        ),
        insert(RecordFamily::Usage, &mount_key, old_usage, false),
    ];
    // Outstanding effects are already included in both new aggregate counters.
    // Extend their release inventory atomically so later definitive replies release
    // the adopted capacity as well, without refunding any spent calls.
    for reservation in
        crate::execution::control::all(runtime, lease, RecordFamily::Reservation).await?
    {
        if reservation.final_record {
            continue;
        }
        let Value::Array(mut keys) = field(&reservation.payload, "usage_keys")?.clone() else {
            return Err(err());
        };
        keys.extend([
            Value::Text(root_key.clone()),
            Value::Text(mount_key.clone()),
        ]);
        writes.push(update(
            &reservation,
            replace(&reservation.payload, [("usage_keys", Value::Array(keys))])?,
            false,
        ));
    }
    Ok(writes)
}
async fn prior_usage(
    runtime: &Runtime,
    lease: &RunLease,
    old_scope: &StoredRecord,
) -> Result<Value, RuntimeError> {
    let old_usage = match runtime
        .store
        .record(
            lease.run_id(),
            &key(RecordFamily::Usage, format!("scope:{}", old_scope.key.id)),
        )
        .await
    {
        Ok(record) => record.payload,
        Err(StoreError::Missing) => object([
            (
                "limits",
                field(&old_scope.payload, "effective_limits")?.clone(),
            ),
            ("calls_spent", Value::Integer(0)),
            ("concurrency_reserved", Value::Integer(0)),
        ])?,
        Err(error) => return Err(error.into()),
    };
    Ok(old_usage)
}
