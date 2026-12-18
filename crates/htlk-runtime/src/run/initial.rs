//! Construct the immutable root checkpoint, artifact writes, usage and timers.
use super::*;

impl PreparedRun {
    pub(crate) fn root(&self) -> Result<ScopeInstanceId, StoreError> {
        ScopeInstanceId::root(&self.run_id, &self.limits).map_err(StoreError::invalid)
    }

    pub(crate) fn initial_records(
        &self,
        now: i64,
        not_after_ms: Option<i64>,
    ) -> Result<Vec<RecordWrite>, StoreError> {
        let root = self.root()?;

        let (deadline, run_deadline) = self.deadlines(now, not_after_ms)?;
        let mut records = vec![self.scope_record(root, now, deadline)?];
        self.artifact_records(now, &mut records)?;
        records.push(self.usage(run_deadline)?);
        if let Some(due) = deadline {
            records.push(timer(
                format!("scope:{root}"),
                "scope_deadline",
                due,
                root,
                &self.limits,
            )?);
        }
        if let Some(due) = run_deadline {
            records.push(timer(
                "run".into(),
                "run_deadline",
                due,
                root,
                &self.limits,
            )?);
        }
        Ok(records)
    }

    fn deadlines(
        &self,
        now: i64,
        not_after_ms: Option<i64>,
    ) -> Result<(Option<i64>, Option<i64>), StoreError> {
        let failed = self.failure.is_some();
        let deadline = if failed {
            None
        } else {
            Some(deadline_value(
                now,
                self.scope_limits.timeout_ms(),
                not_after_ms,
            )?)
        };
        let run_deadline = if failed {
            None
        } else {
            Some(deadline_value(
                now,
                self.run_limits.timeout_ms(),
                not_after_ms,
            )?)
        };
        Ok((deadline, run_deadline))
    }

    fn scope_record(
        &self,
        root: ScopeInstanceId,
        now: i64,
        deadline: Option<i64>,
    ) -> Result<RecordWrite, StoreError> {
        let failed = self.failure.is_some();
        let mut fields = self.scope_fields()?;
        fields.extend(self.outcome_fields(now, deadline)?);
        fields.extend([
            (
                "effective_limits".into(),
                self.scope_limits
                    .to_value(&self.limits)
                    .map_err(StoreError::invalid)?,
            ),
            (
                "requested_limits".into(),
                self.requested_limits
                    .to_value(&self.limits)
                    .map_err(StoreError::invalid)?,
            ),
            ("run_context".into(), Value::Text(root.to_string())),
            ("outputs".into(), Value::Null),
        ]);
        let scope = Value::Map(Map::try_from_entries(fields)?);
        cbor_check(&scope, &self.limits)?;
        Ok(RecordWrite {
            key: RecordKey {
                family: RecordFamily::Scope,
                id: root.to_string(),
            },
            expected_revision: None,
            final_record: failed,
            payload: scope,
        })
    }

    fn scope_fields(&self) -> Result<Vec<(String, Value)>, StoreError> {
        Ok(vec![
            ("record_version".into(), Value::Text("0.1".into())),
            (
                "definition_digest".into(),
                Value::Text(self.definition.to_string()),
            ),
            (
                "origin_executable".into(),
                Value::Text(self.fingerprint.to_string()),
            ),
            (
                "scope_use".into(),
                Value::Array(vec![Value::Text("root".into())]),
            ),
            ("principal".into(), Value::Text(self.principal.clone())),
            (
                "inputs".into(),
                self.inputs
                    .to_value(&self.limits)
                    .map_err(StoreError::invalid)?,
            ),
            (
                "input_checkpoint".into(),
                Value::Bytes(
                    self.inputs
                        .encode(&self.limits)
                        .map_err(StoreError::invalid)?,
                ),
            ),
            (
                "influence_labels".into(),
                self.inputs
                    .influence_labels()
                    .to_value(&self.limits)
                    .map_err(StoreError::invalid)?,
            ),
        ])
    }

    fn outcome_fields(
        &self,
        now: i64,
        deadline: Option<i64>,
    ) -> Result<Vec<(String, Value)>, StoreError> {
        let failed = self.failure.is_some();
        let error = self.failure.as_ref().map_or(Ok(Value::Null), |f| {
            f.to_value(&self.limits).map_err(StoreError::invalid)
        })?;
        let precondition = match self.failure.as_ref() {
            None => Value::Bool(true),
            Some(f) if f.code() == FailureCode::Preconditions => Value::Bool(false),
            Some(_) => error.clone(),
        };
        Ok(vec![
            (
                "status".into(),
                Value::Text(
                    if failed {
                        "failed"
                    } else {
                        "active"
                    }
                    .into(),
                ),
            ),
            ("precondition".into(), precondition),
            ("failure".into(), error),
            (
                "failure_site".into(),
                if failed {
                    Value::Text(format!("/scopes/{}/preconditions", self.definition))
                } else {
                    Value::Null
                },
            ),
            (
                "admitted_at_ms".into(),
                if failed {
                    Value::Null
                } else {
                    Value::Integer(now)
                },
            ),
            (
                "deadline_ms".into(),
                deadline.map_or(Value::Null, Value::Integer),
            ),
        ])
    }

    fn artifact_records(&self, now: i64, records: &mut Vec<RecordWrite>) -> Result<(), StoreError> {
        for artifact in &self.artifacts {
            let metadata = artifact.metadata_at(now).map_err(StoreError::invalid)?;
            let payload = metadata
                .to_value(&self.limits)
                .map_err(StoreError::invalid)?;
            records.push(RecordWrite {
                key: RecordKey {
                    family: RecordFamily::Artifact,
                    id: metadata.artifact_id().to_string(),
                },
                expected_revision: None,
                final_record: true,
                payload,
            });
        }
        Ok(())
    }

    fn usage(&self, run_deadline: Option<i64>) -> Result<RecordWrite, StoreError> {
        let usage = Value::Map(Map::try_from_entries([
            (
                "limits".into(),
                self.run_limits
                    .to_value(&self.limits)
                    .map_err(StoreError::invalid)?,
            ),
            (
                "deadline_ms".into(),
                run_deadline.map_or(Value::Null, Value::Integer),
            ),
            ("calls_spent".into(), Value::Integer(0)),
            (
                "audit_retention_ms".into(),
                Value::Integer(self.audit_retention_ms),
            ),
            ("tokens_spent".into(), Value::Integer(0)),
            ("cost_spent".into(), Value::Integer(0)),
            ("concurrency_reserved".into(), Value::Integer(0)),
            ("principal".into(), Value::Text(self.principal.clone())),
        ])?);
        Ok(RecordWrite {
            key: RecordKey {
                family: RecordFamily::Usage,
                id: "run".into(),
            },
            expected_revision: None,
            final_record: false,
            payload: usage,
        })
    }
}

fn deadline_value(
    now: i64,
    timeout: Option<u64>,
    not_after_ms: Option<i64>,
) -> Result<i64, StoreError> {
    let timeout = timeout.ok_or(StoreError::Invalid)?;
    let timeout = if let Some(bound) = not_after_ms {
        timeout.min(
            u64::try_from(bound.checked_sub(now).ok_or(StoreError::Invalid)?)
                .map_err(StoreError::invalid)?,
        )
    } else {
        timeout
    };
    let timeout = i64::try_from(timeout).map_err(StoreError::invalid)?;
    if timeout <= 0 {
        return Err(StoreError::Invalid);
    }
    now.checked_add(timeout).ok_or(StoreError::Invalid)
}

fn timer(
    id: String,
    kind: &str,
    due: i64,
    scope: ScopeInstanceId,
    limits: &Limits,
) -> Result<RecordWrite, StoreError> {
    let payload = Value::Map(Map::try_from_entries([
        ("kind".into(), Value::Text(kind.into())),
        ("scope_instance_id".into(), Value::Text(scope.to_string())),
        ("due_at_ms".into(), Value::Integer(due)),
        ("generation".into(), Value::Integer(0)),
        ("state".into(), Value::Text("open".into())),
    ])?);
    cbor_check(&payload, limits)?;
    Ok(RecordWrite {
        key: RecordKey {
            family: RecordFamily::Timer,
            id,
        },
        expected_revision: None,
        final_record: false,
        payload,
    })
}

fn cbor_check(value: &Value, limits: &Limits) -> Result<(), StoreError> {
    RecordAccounting::new(limits)?
        .value(value, 0)
        .map_err(StoreError::invalid)
}
