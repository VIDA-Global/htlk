//! Ordinary task boundaries and explicit repeat-until checkpoints.
mod child;
mod iteration;
use super::{
    boundary::{Boundary, validate_selected},
    checkpoint::NodeCompletion,
    model::*,
    step::{self, ScopeState},
};
use crate::store::RecordWrite;
use crate::{
    EvaluationValue, Runtime, RuntimeError,
    failure::{FailureCode, RuntimeFailure},
    identity::{InvocationId, ScopeInstanceId},
    records::SecurityLabels,
    store::{RecordFamily, RunLease, StoredRecord},
};
use htlk_analyzer::{ExpressionSite, ScopeUse};
use htlk_executable::{
    EdgeDestination, Node, Operation, Port, PortTable, ValueReference,
    cbor::{Map, Value},
};
use htlk_executable::{Identifier, digest::Digest};
pub(super) use iteration::close_iteration;
use std::sync::Arc;

pub(super) async fn operate(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    parent: &ScopeState,
    node: &Node,
    record: &StoredRecord,
) -> Result<bool, RuntimeError> {
    let operation = Composite {
        runtime,
        lease,
        parent,
        node,
        record,
    };
    let child = field(&record.payload, "child_scope")?;
    if matches!(child, Value::Null) {
        return operation.open().await;
    }
    let child = runtime
        .store
        .record(lease.run_id(), &key(RecordFamily::Scope, text(child)?))
        .await?;
    if !child.final_record {
        return Ok(false);
    }
    operation.settle(&child).await
}
struct Composite<'a> {
    runtime: &'a Arc<Runtime>,
    lease: &'a RunLease,
    parent: &'a ScopeState,
    node: &'a Node,
    record: &'a StoredRecord,
}
impl Composite<'_> {
    async fn settle(&self, child: &StoredRecord) -> Result<bool, RuntimeError> {
        let Self {
            runtime,
            lease,
            record,
            node,
            ..
        } = *self;
        let influence = self.influence(child)?;
        if string(&child.payload, "status")? != "succeeded" {
            let error = failure(&child.payload, &runtime.config.limits)?;
            step::finish_failure(runtime, lease, record, error.code(), influence).await?;
            return Ok(true);
        }
        if let Operation::Loop { max_iterations, .. } = &node.fields().operation {
            let Value::Bool(until) = field(&child.payload, "until")? else {
                return Err(err());
            };
            if !until {
                return self.advance(child, *max_iterations, influence).await;
            }
        }
        self.accept(child, influence).await
    }
    fn influence(&self, child: &StoredRecord) -> Result<SecurityLabels, RuntimeError> {
        let limits = &self.runtime.config.limits;
        Ok(
            labels(&self.record.payload, limits)?
                .union(&labels(&child.payload, limits)?, limits)?,
        )
    }
    async fn advance(
        &self,
        child: &StoredRecord,
        max_iterations: u64,
        influence: SecurityLabels,
    ) -> Result<bool, RuntimeError> {
        let Self {
            runtime,
            lease,
            record,
            ..
        } = *self;
        let iteration = number(&child.payload, "iteration")? as u64;
        if iteration + 1 >= max_iterations {
            step::finish_failure(runtime, lease, record, FailureCode::LoopLimit, influence).await?;
            return Ok(true);
        }
        let payload = replace(
            &record.payload,
            [
                ("iteration", Value::Integer((iteration + 1) as i64)),
                ("next", field(&child.payload, "next")?.clone()),
                ("child_scope", Value::Null),
                (
                    "influence_labels",
                    influence.to_value(&runtime.config.limits)?,
                ),
            ],
        )?;
        step::commit(
            runtime,
            lease,
            format!("loop-advance:{}:{}", record.key.id, iteration),
            vec![update(record, payload, false)],
            None,
        )
        .await?;
        Ok(true)
    }
    async fn accept(
        &self,
        child: &StoredRecord,
        influence: SecurityLabels,
    ) -> Result<bool, RuntimeError> {
        let Self {
            runtime,
            lease,
            record,
            node,
            parent,
            ..
        } = *self;
        let outputs = field(&child.payload, "outputs")?;
        let parents = map(outputs)?
            .iter()
            .filter_map(|(_, v)| entry(v).transpose())
            .collect::<Result<Vec<_>, _>>()?;
        step::accept_node(
            runtime,
            lease,
            parent,
            node,
            record,
            step::OutputProposal {
                values: outputs,
                influence,
                parents,
            },
        )
        .await?;
        Ok(true)
    }
}
