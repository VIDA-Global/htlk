//! Settle scope bindings before checking the output contract and fresh deadline.
use super::*;
use crate::records::InputManifest;

pub(super) async fn close_scope(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
) -> Result<bool, RuntimeError> {
    // An inspection position exposes only the last revision per key. Both
    // ordinary and iteration scopes must be visible as active before closing.
    if PURE_DRAFT
        .try_with(|draft| {
            let mut d = draft.borrow_mut();
            let opens = d.opens(&scope.record.key);
            d.needs_visibility |= opens;
            opens
        })
        .unwrap_or(false)
    {
        return Ok(false);
    }
    if map(&scope.record.payload)?.get("loop_invocation").is_some() {
        return crate::execution::composite::close_iteration(runtime, lease, scope).await;
    }
    let destinations = scope
        .definition
        .fields()
        .outputs
        .iter()
        .map(|(port, _)| (port.clone(), EdgeDestination::Output(port.clone())))
        .collect();
    let (selected, writes) = bindings(runtime, lease, scope, destinations).await?;
    if !writes.is_empty() {
        commit(
            runtime,
            lease,
            format!(
                "scope-guards:{}",
                writes
                    .iter()
                    .map(|w| w.key.id.as_str())
                    .collect::<Vec<_>>()
                    .join("|")
            ),
            writes,
            None,
        )
        .await?;
        return Ok(true);
    }
    if selected.values().any(BindingDecision::is_pending) {
        return Ok(false);
    }
    // Terminal state is never proposed. Validate children using exactly
    // the same bindings, authorization and postconditions as a single step.
    // Extension roots have distinct IDs but share the root use site.
    if drafting() && matches!(scope.site, ScopeUse::Root) {
        return Ok(false);
    }
    validate(runtime, lease, scope, selected).await
}

async fn validate(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    selected: BTreeMap<Identifier, BindingDecision>,
) -> Result<bool, RuntimeError> {
    let mut boundary_writes = binding_writes(scope.id, "$outputs", &selected, runtime)?;
    let influence = protection(runtime, scope, &selected)?;
    let validation = validate_selected(
        runtime,
        scope,
        &scope.definition.fields().outputs,
        &selected,
        &influence,
        Boundary::Output,
    )
    .await?;
    let manifest = match validation {
        Ok(manifest) => manifest,
        Err(rejected) => {
            boundary_writes.extend(validation_diagnostics(
                runtime,
                scope,
                None,
                "outputs",
                &rejected.diagnostics,
                &influence,
            )?);
            scope_failure_with(
                runtime,
                lease,
                scope,
                rejected.primary,
                influence,
                boundary_writes,
            )
            .await?;
            return Ok(true);
        },
    };
    check(runtime, lease, scope, manifest, boundary_writes).await
}

fn protection(
    runtime: &Runtime,
    scope: &ScopeState,
    selected: &BTreeMap<Identifier, BindingDecision>,
) -> Result<SecurityLabels, RuntimeError> {
    let influence = SecurityLabels::combine(
        std::iter::once(&labels(&scope.record.payload, &runtime.config.limits)?)
            .chain(selected.values().map(BindingDecision::influence))
            .chain(
                scope
                    .nodes
                    .values()
                    .map(|node| labels(&node.payload, &runtime.config.limits))
                    .collect::<Result<Vec<_>, _>>()?
                    .iter(),
            ),
        &runtime.config.limits,
    )?;
    Ok(influence)
}

async fn check(
    runtime: &Arc<Runtime>,
    lease: &RunLease,
    scope: &ScopeState,
    manifest: InputManifest,
    mut boundary_writes: Vec<RecordWrite>,
) -> Result<bool, RuntimeError> {
    let frame = frame(
        runtime,
        lease,
        scope,
        None,
        Some((
            &manifest.to_value(&runtime.config.limits)?,
            &scope.definition.fields().outputs,
        )),
    )
    .await?;
    let post = frame.evaluate(
        &scope.executable,
        &scope.site,
        &ExpressionSite::Postconditions,
    )?;
    let influence = manifest
        .influence_labels()
        .union(&post.influence, &runtime.config.limits)?;
    if let Some(error) = condition_error(&post, FailureCode::Postconditions) {
        boundary_writes.push(contract_diagnostic(
            runtime,
            DiagnosticSite {
                scope,
                node: None,
                site: "postconditions",
                revision: scope.record.revision,
            },
            &error,
            &influence,
        )?);
        scope_failure_with(runtime, lease, scope, error, influence, boundary_writes).await?;
        return Ok(true);
    }
    let payload = succeeded(runtime, scope, &manifest, &influence)?;
    publish(runtime, lease, scope, payload, boundary_writes).await
}

fn succeeded(
    runtime: &Runtime,
    scope: &ScopeState,
    manifest: &InputManifest,
    influence: &SecurityLabels,
) -> Result<Value, RuntimeError> {
    let payload = replace(
        &scope.record.payload,
        [
            ("status", Value::Text("succeeded".into())),
            ("outputs", manifest.to_value(&runtime.config.limits)?),
            (
                "influence_labels",
                influence.to_value(&runtime.config.limits)?,
            ),
        ],
    )?;
    Ok(payload)
}

async fn publish(
    runtime: &Runtime,
    lease: &RunLease,
    scope: &ScopeState,
    payload: Value,
    mut boundary_writes: Vec<RecordWrite>,
) -> Result<bool, RuntimeError> {
    let root = runtime.store.run_header(lease.run_id()).await?.root_scope == scope.id;
    let fresh = runtime
        .store
        .coordinator_time(runtime.clock.now_ms()?)
        .await?;
    if due(&scope.record.payload, fresh)? {
        if drafting() {
            // Control writes must run on the committed path.
            return Ok(false);
        }
        stop_scope(runtime, lease, scope, FailureCode::Timeout).await?;
        return Ok(true);
    }
    boundary_writes.push(update(&scope.record, payload, true));
    commit(
        runtime,
        lease,
        format!("scope-succeed:{}:{}", scope.id, scope.record.revision),
        boundary_writes,
        if root {
            Some(RunStatus::Succeeded)
        } else {
            None
        },
    )
    .await?;
    Ok(true)
}
