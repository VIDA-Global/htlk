//! Reduce input decisions only after a settled true guard.
use super::*;
/// Stable per-input failure, sorted by declared decoded UTF-8 port name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputBindingFailure {
    /// Destination input.
    pub port: Identifier,
    /// Nonempty canonical edge failures.
    pub failures: Vec<BindingFailure>,
}
/// Guard/input selection gate. InputsReady still requires actual-value checks,
/// preconditions and one-time manifest admission; it is not an execution permit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmissionDecision {
    /// Guard or at least one relevant input is unfinished.
    Pending,
    /// False guard, with no input inspection/evaluation.
    GuardSkipped(SecurityLabels),
    /// Failed guard, with no input inspection/evaluation.
    GuardFailed(GuardEvaluation),
    /// All bindings settled; the UTF-8-lowest failing input is primary.
    InputsFailed {
        /// Nonempty sorted destination failures, retaining all edge causes.
        failures: Vec<InputBindingFailure>,
        /// Guard and all relevant binding influences.
        influence: SecurityLabels,
    },
    /// Required absence only after binding errors were ruled out.
    RequiredAbsent {
        /// All absent required ports in UTF-8 order.
        ports: Vec<Identifier>,
        /// Includes protected absence/guard decisions.
        influence: SecurityLabels,
    },
    /// Ready for value validation and the precondition phase.
    InputsReady(SecurityLabels),
}
/// Applies guard-first and all-input error-before-absence admission precedence.
/// False/pending/error guards do not even inspect a supplied input inventory.
///
/// # Errors
/// Returns incomplete/unknown/duplicate diagnostic inventory or metadata limits.
pub fn reduce_admission(
    guard: GuardEvaluation,
    ports: &PortTable,
    bindings: &BTreeMap<Identifier, BindingDecision>,
    limits: &Limits,
) -> Result<AdmissionDecision, ReducerError> {
    check_guard(&guard, limits)?;
    match guard.state {
        GuardState::Pending => return Ok(AdmissionDecision::Pending),
        GuardState::Value(false) => return Ok(AdmissionDecision::GuardSkipped(guard.influence)),
        GuardState::Error(_) => return Ok(AdmissionDecision::GuardFailed(guard)),
        GuardState::Value(true) => {}
    }
    inputs(guard.influence, ports, bindings, limits)
}
fn check_guard(guard: &GuardEvaluation, limits: &Limits) -> Result<(), ReducerError> {
    let mut guard_budget = RecordAccounting::new(limits)?;
    guard_budget.value(&guard.influence.to_value(limits)?, 0)?;
    check_causes(&guard.causes, &mut guard_budget)?;
    if let GuardState::Error(error) = &guard.state {
        charge_error(error, &mut guard_budget, limits, 0)?;
    }
    Ok(())
}
fn inputs(
    guard: SecurityLabels,
    ports: &PortTable,
    bindings: &BTreeMap<Identifier, BindingDecision>,
    limits: &Limits,
) -> Result<AdmissionDecision, ReducerError> {
    if bindings.len() != ports.len()
        || bindings
            .keys()
            .any(|name| ports.get(name.as_str()).is_none())
    {
        return Err(ReducerError::InvalidPlan);
    }
    if bindings.values().any(BindingDecision::is_pending) {
        return Ok(AdmissionDecision::Pending);
    }
    let influence = SecurityLabels::combine(
        std::iter::once(&guard).chain(bindings.values().map(BindingDecision::influence)),
        limits,
    )?;
    settled(ports, bindings, influence, limits)
}
fn settled(
    ports: &PortTable,
    bindings: &BTreeMap<Identifier, BindingDecision>,
    influence: SecurityLabels,
    limits: &Limits,
) -> Result<AdmissionDecision, ReducerError> {
    let mut failures = Vec::new();
    let mut absent = Vec::new();
    let mut budget = RecordAccounting::new(limits)?;
    budget.collection(ports.len(), 0)?;
    for (name, port) in ports.iter() {
        budget.text(name.as_str(), 1)?;
        match &bindings[name] {
            BindingDecision::Failed {
                failures: causes, ..
            } => {
                validate_failures(causes, &mut budget, limits)?;
                failures.push(InputBindingFailure {
                    port: name.clone(),
                    failures: causes.clone(),
                });
            }
            BindingDecision::Absent { .. } if port.required() => absent.push(name.clone()),
            BindingDecision::Value { .. } | BindingDecision::Absent { .. } => {}
            BindingDecision::Pending { .. } => return Err(ReducerError::InvalidPlan),
        }
    }
    Ok(outcome(failures, absent, influence))
}
fn outcome(
    failures: Vec<InputBindingFailure>,
    absent: Vec<Identifier>,
    influence: SecurityLabels,
) -> AdmissionDecision {
    if !failures.is_empty() {
        AdmissionDecision::InputsFailed {
            failures,
            influence,
        }
    } else if !absent.is_empty() {
        AdmissionDecision::RequiredAbsent {
            ports: absent,
            influence,
        }
    } else {
        AdmissionDecision::InputsReady(influence)
    }
}

fn validate_failures(
    causes: &[BindingFailure],
    budget: &mut RecordAccounting<'_>,
    limits: &Limits,
) -> Result<(), ReducerError> {
    if causes.is_empty() || causes.windows(2).any(|p| p[0].edge >= p[1].edge) {
        return Err(ReducerError::InvalidPlan);
    }
    for cause in causes {
        charge_error(&cause.error, budget, limits, 1)?;
        if let Some(error) = &cause.source_error {
            charge_error(error, budget, limits, 1)?;
        }
        check_causes(&cause.causes, budget)?;
    }
    Ok(())
}
