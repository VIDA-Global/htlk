//! Dispatch admitted operations, keeping storage failures distinct from node failures.
use super::*;
use crate::execution::{composite, mcp, waits};

pub(super) async fn operate(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    node: &Node,
    record: &StoredRecord,
    response_sequence: Option<i64>,
) -> Result<bool, RuntimeError> {
    let result = match &node.fields().operation {
        Operation::Eval(_) => return evaluate(runtime, lease, scope, node, record).await,
        Operation::Inspect(query) => {
            return observe(runtime, lease, scope, node, record, *query).await;
        },
        Operation::Scope(_) | Operation::Loop { .. } => {
            return composite::operate(runtime, lease, scope, node, record).await;
        },
        Operation::Wait { .. } => waits::operate(runtime, lease, scope, node, record).await,
        Operation::Mcp { .. } => {
            mcp::operate(runtime, lease, scope, node, record, response_sequence).await
        },
    };
    settle(runtime, lease, record, result).await
}

async fn settle(
    runtime: &Runtime,
    lease: &RunLease,
    record: &StoredRecord,
    result: Result<bool, RuntimeError>,
) -> Result<bool, RuntimeError> {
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

async fn observe(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    node: &Node,
    record: &StoredRecord,
    query: htlk_executable::InspectionQuery,
) -> Result<bool, RuntimeError> {
    processing::check()?;
    let mut influence = labels(&record.payload, &runtime.config.limits)?;
    let context =
        crate::InspectionContext::new(scope.context.clone(), Some(lease.run_id().clone()));
    let result = observation(runtime, &context, record, query, &mut influence).await;
    processing::check()?;
    let proposed = match result {
        Ok(value) => present(value)?,
        Err(RuntimeError::Storage(error)) => return Err(error.into()),
        Err(error) => {
            finish_failure(runtime, lease, record, error.code(), influence).await?;
            return Ok(true);
        },
    };
    accept_node(
        runtime,
        lease,
        scope,
        node,
        record,
        OutputProposal {
            values: &proposed,
            influence,
            parents: vec![],
        },
    )
    .await?;
    Ok(true)
}

async fn observation(
    runtime: &Runtime,
    context: &crate::InspectionContext,
    record: &StoredRecord,
    query: htlk_executable::InspectionQuery,
    influence: &mut SecurityLabels,
) -> Result<Value, RuntimeError> {
    let inspector = runtime
        .inspection
        .as_ref()
        .ok_or_else(|| RuntimeError::failure(FailureCode::Policy))?;
    let limits = &runtime.config.limits;
    inspector.classify(context, query, influence, limits)?;
    let inputs = observation_inputs(runtime, context, record, influence).await?;
    processing::check()?;
    inspector
        .observe(context, query, inputs, influence, limits)
        .await
}

async fn observation_inputs<'a>(
    runtime: &Runtime,
    context: &crate::InspectionContext,
    record: &'a StoredRecord,
    influence: &mut SecurityLabels,
) -> Result<BTreeMap<&'a str, Value>, RuntimeError> {
    let limits = &runtime.config.limits;
    let mut inputs = BTreeMap::new();
    for (name, input) in map(field(&record.payload, "inputs")?)?.iter() {
        if let Some(id) = entry(input)? {
            processing::check()?;
            let value = runtime.read_artifact(context.host(), id).await?;
            *influence = influence.union(value.metadata.security_labels(), limits)?;
            inputs.insert(name, value.value);
        }
    }
    Ok(inputs)
}

fn present(value: Value) -> Result<Value, RuntimeError> {
    proposal(EvaluationValue::Present(value))?.ok_or_else(err)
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
