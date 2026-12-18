//! Compute the cancellation closure before committing all affected records.
use super::*;
use crate::store::{RecordWrite, RunHeader};
#[cfg(test)]
mod tests;

pub(in crate::execution) enum Target {
    Run,
    Scope(String),
    Invocation(String),
}

impl Target {
    fn whole(&self) -> bool {
        matches!(self, Self::Run)
    }

    fn invocation(&self, id: &str) -> bool {
        matches!(self,Self::Invocation(node) if node==id)
    }

    fn primary(&self, id: &str, header: &RunHeader) -> bool {
        match self {
            Self::Scope(scope) => scope == id,
            Self::Run => id == header.root_scope.to_string(),
            Self::Invocation(_) => false,
        }
    }

    fn command(&self, sequence: i64) -> String {
        let (scope, node) = match self {
            Self::Run => ("run", "none"),
            Self::Scope(id) => (id.as_str(), "none"),
            Self::Invocation(id) => ("run", id.as_str()),
        };
        format!("stop:{scope}:{node}:{sequence}")
    }

    fn includes(&self, id: &str, nodes: &[StoredRecord], affected: &BTreeSet<String>) -> bool {
        self.invocation(id)
            || nodes.iter().any(|node| {
                node.key.id == id
                    && string(&node.payload, "scope_instance_id")
                        .is_ok_and(|id| affected.contains(&id))
            })
    }

    fn affected(
        &self,
        scopes: &[StoredRecord],
        nodes: &[StoredRecord],
    ) -> Result<BTreeSet<String>, RuntimeError> {
        if self.whole() {
            return Ok(scopes.iter().map(|scope| scope.key.id.clone()).collect());
        }
        let mut affected = BTreeSet::new();
        if let Self::Scope(scope) = self {
            affected.insert(scope.clone());
        }
        // Every productive pass adds at least one of the stored scopes.
        // Reverse parent order can require one pass per descendant.
        for _ in scopes {
            let before = affected.len();
            for scope in scopes {
                if !affected.contains(&scope.key.id)
                    && let Some(Value::Text(parent)) = map(&scope.payload)?.get("parent_invocation")
                    && self.includes(parent, nodes, &affected)
                {
                    affected.insert(scope.key.id.clone());
                }
            }
            if before == affected.len() {
                break;
            }
        }
        Ok(affected)
    }
}

pub(in crate::execution) async fn stop(
    runtime: &Runtime,
    lease: &RunLease,
    target: Target,
    code: FailureCode,
    cancel: bool,
    extra: Vec<RecordWrite>,
) -> Result<(), RuntimeError> {
    let header = runtime.store.run_header(lease.run_id()).await?;
    if header.status.is_terminal() {
        return Ok(());
    }
    let scopes = all(runtime, lease, RecordFamily::Scope).await?;
    let nodes = all(runtime, lease, RecordFamily::Invocation).await?;
    let affected = target.affected(&scopes, &nodes)?;
    let mut stop = Stop {
        runtime,
        target,
        affected,
        code,
        cancel,
        writes: extra,
    };
    let protection = stop.nodes(&nodes)?;
    stop.scopes(&scopes, &header, protection)?;
    stop.waits(lease, &nodes).await?;
    stop.commit(lease, &header).await
}

struct Stop<'a> {
    runtime: &'a Runtime,
    target: Target,
    affected: BTreeSet<String>,
    code: FailureCode,
    cancel: bool,
    writes: Vec<RecordWrite>,
}

impl Stop<'_> {
    fn outcome(&self, direct: bool) -> (&'static str, RuntimeFailure) {
        let status = if direct && !self.cancel {
            "failed"
        } else {
            "cancelled"
        };
        let code = if direct {
            self.code
        } else {
            FailureCode::Cancelled
        };
        (status, RuntimeFailure::new(code))
    }

    fn nodes(&mut self, nodes: &[StoredRecord]) -> Result<Vec<SecurityLabels>, RuntimeError> {
        let runtime = self.runtime;
        let mut protection = Vec::new();
        for node in nodes {
            if node.final_record {
                continue;
            }
            let direct = self.target.invocation(&node.key.id);
            if self.target.whole()
                || direct
                || self
                    .affected
                    .contains(&string(&node.payload, "scope_instance_id")?)
            {
                protection.push(labels(&node.payload, &runtime.config.limits)?);
                self.node(node, direct)?;
            }
        }
        Ok(protection)
    }

    fn node(&mut self, node: &StoredRecord, direct: bool) -> Result<(), RuntimeError> {
        let (status, error) = self.outcome(direct);
        self.writes.push(update(
            node,
            replace(
                &node.payload,
                [
                    ("status", Value::Text(status.into())),
                    (
                        "failure",
                        error
                            .to_value(&self.runtime.config.limits)
                            .map_err(RuntimeError::invariant)?,
                    ),
                    ("reason", Value::Null),
                ],
            )?,
            true,
        ));
        Ok(())
    }

    fn scopes(
        &mut self,
        scopes: &[StoredRecord],
        header: &RunHeader,
        mut protection: Vec<SecurityLabels>,
    ) -> Result<(), RuntimeError> {
        let runtime = self.runtime;
        for scope in scopes {
            if scope.final_record || !self.affected.contains(&scope.key.id) {
                continue;
            }
            protection.push(labels(&scope.payload, &runtime.config.limits)?);
        }
        let influence = SecurityLabels::combine(protection.iter(), &runtime.config.limits)?;
        for scope in scopes {
            if scope.final_record || !self.affected.contains(&scope.key.id) {
                continue;
            }
            let primary = self.target.primary(&scope.key.id, header);
            self.scope(scope, primary, &influence)?;
        }
        Ok(())
    }

    fn scope(
        &mut self,
        scope: &StoredRecord,
        primary: bool,
        influence: &SecurityLabels,
    ) -> Result<(), RuntimeError> {
        let (status, error) = self.outcome(primary);
        self.writes.push(update(
            scope,
            replace(
                &scope.payload,
                [
                    ("status", Value::Text(status.into())),
                    (
                        "failure",
                        error
                            .to_value(&self.runtime.config.limits)
                            .map_err(RuntimeError::invariant)?,
                    ),
                    (
                        "influence_labels",
                        influence.to_value(&self.runtime.config.limits)?,
                    ),
                ],
            )?,
            true,
        ));
        Ok(())
    }

    async fn waits(
        &mut self,
        lease: &RunLease,
        nodes: &[StoredRecord],
    ) -> Result<(), RuntimeError> {
        for wait in all(self.runtime, lease, RecordFamily::Wait).await? {
            if wait.final_record {
                continue;
            }
            let invocation = string(&wait.payload, "invocation_id")?;
            if self.target.whole() || self.target.includes(&invocation, nodes, &self.affected) {
                self.wait(&wait)?;
            }
        }
        Ok(())
    }

    fn wait(&mut self, wait: &StoredRecord) -> Result<(), RuntimeError> {
        let state = if self.code == FailureCode::ApprovalDenied
            && string(&wait.payload, "purpose")? == "approval"
        {
            "expired"
        } else {
            "cancelled"
        };
        self.writes.push(update(
            wait,
            replace(&wait.payload, [("state", Value::Text(state.into()))])?,
            true,
        ));
        Ok(())
    }

    async fn commit(self, lease: &RunLease, header: &RunHeader) -> Result<(), RuntimeError> {
        let whole = self.target.whole();
        let Self {
            runtime,
            writes,
            affected,
            cancel,
            ..
        } = self;
        let root_affected = whole || affected.contains(&header.root_scope.to_string());
        let status = if root_affected {
            Some(if cancel {
                RunStatus::Cancelled
            } else {
                RunStatus::Failed
            })
        } else {
            None
        };
        if !writes.is_empty() || status.is_some() {
            let stopped = if whole {
                None
            } else {
                Some(
                    writes
                        .iter()
                        .filter(|w| w.key.family == RecordFamily::Invocation && w.final_record)
                        .map(|w| w.key.id.clone())
                        .collect::<BTreeSet<_>>(),
                )
            };
            step::commit(
                runtime,
                lease,
                self.target.command(header.sequence),
                writes,
                status,
            )
            .await?;
            runtime.mcp_control.cancel(lease.run_id(), stopped.as_ref());
        }
        Ok(())
    }
}
