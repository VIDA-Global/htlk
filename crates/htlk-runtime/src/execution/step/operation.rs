//! Dispatch admitted operations, keeping storage failures distinct from node failures.
use super::*;
use crate::execution::{composite, mcp, waits};

pub(super) async fn operate(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    node: &Node,
    record: &StoredRecord,
) -> Result<bool, RuntimeError> {
    let result = match &node.fields().operation {
        Operation::Eval(_) => return evaluate(runtime, lease, scope, node, record).await,
        Operation::Inspect(_) => Err(RuntimeError::failure(FailureCode::Policy)),
        Operation::Scope(_) | Operation::Loop { .. } => {
            return composite::operate(runtime, lease, scope, node, record).await;
        },
        Operation::Wait { .. } => waits::operate(runtime, lease, scope, node, record).await,
        Operation::Mcp { .. } => mcp::operate(runtime, lease, scope, node, record).await,
    };
    match result {
        Ok(changed) => Ok(changed),
        Err(error @ RuntimeError::Storage(_)) => Err(error),
        Err(error) => {
            finish_failure(
                runtime,
                lease,
                record,
                error.code(),
                labels(&record.payload, &runtime.config.limits)?,
            )
            .await?;
            Ok(true)
        },
    }
}

async fn evaluate(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    node: &Node,
    record: &StoredRecord,
) -> Result<bool, RuntimeError> {
    let frame = frame(
        runtime,
        lease,
        scope,
        Some((&record.payload, &node.fields().inputs)),
        None,
    )
    .await?;
    let evaluated = frame.evaluate(
        &scope.executable,
        &scope.site,
        &ExpressionSite::Eval(node.id().clone()),
    )?;
    let result = match evaluated.result {
        Ok(result) => result.value,
        Err(error) => {
            finish_failure(runtime, lease, record, error.code(), evaluated.influence).await?;
            return Ok(true);
        },
    };
    let Some(proposed) = proposal(result)? else {
        return Ok(false);
    };
    accept_node(
        runtime,
        lease,
        scope,
        node,
        record,
        OutputProposal {
            values: &proposed,
            influence: evaluated.influence,
            parents: vec![],
        },
    )
    .await?;
    Ok(true)
}

fn proposal(result: EvaluationValue) -> Result<Option<Value>, RuntimeError> {
    let value = match result {
        EvaluationValue::Present(value) => {
            object([("state", Value::Text("value".into())), ("value", value)])?
        },
        EvaluationValue::Absent => absent()?,
        EvaluationValue::Pending => return Ok(None),
    };
    let proposed = Value::Map(Map::try_from_entries([("value".into(), value)])?);
    Ok(Some(proposed))
}
