//! Deterministic guard-first destination selection and input presence reduction.
//! Decisions are proposals: actual-value authorization/type checks, contracts,
//! manifest freezing and final persistence remain coordinator responsibilities.
mod admission;
use crate::{
    failure::{FailureCause, FailureCode, RuntimeFailure},
    identity::ArtifactId,
    records::{RuntimeRecordError, SecurityLabels, SourceState},
};
pub use admission::{AdmissionDecision, InputBindingFailure, reduce_admission};
use htlk_executable::{
    Identifier, PortTable,
    cbor::{self, Limits},
    record_accounting::{EncodingLimitError, RecordAccounting},
};
use std::{collections::BTreeMap, fmt};

/// One lazily evaluated strict Boolean guard, with pending separate from data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuardState {
    /// A named evaluated dependency has not settled.
    Pending,
    /// Settled true or false.
    Value(bool),
    /// Immutable expression/contract failure, never logical false.
    Error(RuntimeFailure),
}

/// A guard's evaluated influence and protected causal links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardEvaluation {
    /// Strict result, pending or error.
    pub state: GuardState,
    /// Labels of evaluated dependencies/decisions, including absence.
    pub influence: SecurityLabels,
    /// Protected references retained if this guard fails.
    pub causes: Vec<FailureCause>,
}

/// Selected source availability and boundary/outcome protection. No source is
/// resolved at all unless candidate guards settle with exactly one true writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabeledSource {
    /// Accepted value ID, absence, pending or unavailable causal failure.
    pub state: SourceState,
    /// Source boundary/artifact or absence/outcome protection.
    pub influence: SecurityLabels,
    /// Optional selected producer cause.
    pub cause: Option<FailureCause>,
}

/// One deterministic destination failure and its protected causal evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingFailure {
    /// Canonical candidate edge location.
    pub edge: Identifier,
    /// Stable binding/guard failure.
    pub error: RuntimeFailure,
    /// Original selected producer error, distinct from E_DEPENDENCY.
    pub source_error: Option<RuntimeFailure>,
    /// Protected invocation/location links.
    pub causes: Vec<FailureCause>,
}

/// Uniform selection proposal for node inputs, public outputs and loop next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindingDecision {
    /// Guards or the sole selected source are pending; never freeze this result.
    Pending {
        /// Pending candidate guards, or the sole waiting source edge.
        waiting_edges: Vec<Identifier>,
        /// Known source selection, only after every guard settles.
        selected_edge: Option<Identifier>,
        /// Already settled guard failures retained until every guard settles.
        guard_failures: Vec<BindingFailure>,
        /// Evaluated influence accumulated so far.
        influence: SecurityLabels,
    },
    /// Selected accepted artifact. The coordinator must authorize/validate transfer
    /// before making it available to the destination operation/boundary.
    Value {
        /// Sole true candidate.
        edge: Identifier,
        /// Existing immutable value identity, including present-null values.
        artifact_id: ArtifactId,
        /// All guard and selected source protection.
        influence: SecurityLabels,
    },
    /// No active candidate or a sole selected absent source.
    Absent {
        /// None if no guard selected a source.
        selected_edge: Option<Identifier>,
        /// Protection of the decisions producing absence.
        influence: SecurityLabels,
    },
    /// Settled failures ordered by canonical edge ID. The first is primary;
    /// remaining causes are retained rather than chosen by completion timing.
    Failed {
        /// Nonempty canonical failure list produced by the reducer.
        failures: Vec<BindingFailure>,
        /// All evaluated guard/selected source influences.
        influence: SecurityLabels,
    },
}

impl BindingDecision {
    /// Whether selection is unfinished.
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    /// Protection retained even for pending, absence and failure decisions.
    pub fn influence(&self) -> &SecurityLabels {
        match self {
            Self::Pending { influence, .. }
            | Self::Value { influence, .. }
            | Self::Absent { influence, .. }
            | Self::Failed { influence, .. } => influence,
        }
    }
}

/// Evaluates all guards in canonical edge order, waits for ALL of them, applies
/// error/conflict/absence precedence, and resolves only a unique selected source.
/// Resolver callbacks must perform pure/local reads, never dispatch effects.
/// No static exclusivity warning/proof suppresses the runtime uniqueness check.
///
/// # Errors
/// Returns duplicate candidate IDs or configured metadata/causal resource limits.
pub fn reduce_binding(
    candidates: &[Identifier],
    guard: impl FnMut(&Identifier) -> GuardEvaluation,
    mut source: impl FnMut(&Identifier) -> LabeledSource,
    limits: &Limits,
) -> Result<BindingDecision, ReducerError> {
    match select_binding(candidates, guard, limits)? {
        BindingSelection::Settled(decision) => Ok(decision),
        BindingSelection::Source(selected) => {
            let source = source(selected.edge());
            selected.resolve(source)
        },
    }
}

/// Guard reduction is independent of source interpretation, which may fail at
/// the checkpoint boundary. Only a unique selected source may be inspected.
pub(crate) enum BindingSelection<'a> {
    Settled(BindingDecision),
    Source(SelectedBinding<'a>),
}

pub(crate) struct SelectedBinding<'a> {
    edge: Identifier,
    influence: SecurityLabels,
    budget: RecordAccounting<'a>,
    limits: &'a Limits,
}

pub(crate) fn select_binding<'a>(
    candidates: &[Identifier],
    mut guard: impl FnMut(&Identifier) -> GuardEvaluation,
    limits: &'a Limits,
) -> Result<BindingSelection<'a>, ReducerError> {
    let mut budget = RecordAccounting::new(limits)?;
    budget.collection(candidates.len(), 0)?;

    let edges = ordered_edges(candidates, &mut budget)?;
    let mut guards = Guards::default();
    for edge in edges {
        guards.evaluate(edge, guard(edge), &mut budget, limits)?;
    }
    guards.select(budget, limits)
}

fn ordered_edges<'a>(
    candidates: &'a [Identifier],
    budget: &mut RecordAccounting<'_>,
) -> Result<Vec<&'a Identifier>, ReducerError> {
    for edge in candidates {
        budget.text(edge.as_str(), 1)?;
    }
    let mut edges = candidates.iter().collect::<Vec<_>>();
    edges.sort();
    if edges.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(ReducerError::InvalidPlan);
    }
    Ok(edges)
}

#[derive(Default)]
struct Guards {
    evaluated: Vec<GuardEvaluation>,
    pending: Vec<Identifier>,
    selected: Vec<Identifier>,
    failures: Vec<BindingFailure>,
}

impl Guards {
    fn evaluate(
        &mut self,
        edge: &Identifier,
        result: GuardEvaluation,
        budget: &mut RecordAccounting<'_>,
        limits: &Limits,
    ) -> Result<(), ReducerError> {
        budget.value(&result.influence.to_value(limits)?, 1)?;
        check_causes(&result.causes, budget)?;
        match &result.state {
            GuardState::Pending => self.pending.push(edge.clone()),
            GuardState::Value(true) => self.selected.push(edge.clone()),
            GuardState::Value(false) => {},
            GuardState::Error(error) => {
                charge_error(error, budget, limits, 1)?;
                self.failures.push(BindingFailure {
                    edge: edge.clone(),
                    error: error.clone(),
                    source_error: None,
                    causes: result.causes.clone(),
                });
            },
        }
        self.evaluated.push(result);
        Ok(())
    }

    fn select<'a>(
        self,
        budget: RecordAccounting<'a>,
        limits: &'a Limits,
    ) -> Result<BindingSelection<'a>, ReducerError> {
        let Self {
            evaluated,
            pending,
            mut selected,
            failures,
        } = self;
        let influence = SecurityLabels::combine(evaluated.iter().map(|g| &g.influence), limits)?;
        if !pending.is_empty() {
            return Ok(BindingSelection::Settled(BindingDecision::Pending {
                waiting_edges: pending,
                selected_edge: None,
                guard_failures: failures,
                influence,
            }));
        }
        if !failures.is_empty() {
            return Ok(BindingSelection::Settled(BindingDecision::Failed {
                failures,
                influence,
            }));
        }
        if selected.len() > 1 {
            let failures = selected
                .into_iter()
                .map(|edge| BindingFailure {
                    edge,
                    error: RuntimeFailure::new(FailureCode::BindingConflict),
                    source_error: None,
                    causes: vec![],
                })
                .collect();
            return Ok(BindingSelection::Settled(BindingDecision::Failed {
                failures,
                influence,
            }));
        }
        let Some(edge) = selected.pop() else {
            return Ok(BindingSelection::Settled(BindingDecision::Absent {
                selected_edge: None,
                influence,
            }));
        };
        Ok(BindingSelection::Source(SelectedBinding {
            edge,
            influence,
            budget,
            limits,
        }))
    }
}

fn charge_error(
    error: &RuntimeFailure,
    budget: &mut RecordAccounting<'_>,
    limits: &Limits,
    depth: usize,
) -> Result<(), ReducerError> {
    budget.value(
        &error
            .to_value(limits)
            .map_err(|_| ReducerError::InvalidPlan)?,
        depth,
    )?;
    Ok(())
}

impl SelectedBinding<'_> {
    pub(crate) fn edge(&self) -> &Identifier {
        &self.edge
    }

    pub(crate) fn resolve(self, selected: LabeledSource) -> Result<BindingDecision, ReducerError> {
        let Self {
            edge,
            influence,
            mut budget,
            limits,
        } = self;
        let influence = source_influence(influence, &selected, &mut budget, limits)?;
        Ok(match selected.state {
            SourceState::Pending => BindingDecision::Pending {
                waiting_edges: vec![edge.clone()],
                selected_edge: Some(edge),
                guard_failures: vec![],
                influence,
            },
            SourceState::Value(artifact_id) => BindingDecision::Value {
                edge,
                artifact_id,
                influence,
            },
            SourceState::Absent => BindingDecision::Absent {
                selected_edge: Some(edge),
                influence,
            },
            SourceState::Unavailable(error) => {
                charge_error(&error, &mut budget, limits, 1)?;
                BindingDecision::Failed {
                    failures: vec![BindingFailure {
                        edge,
                        error: RuntimeFailure::new(FailureCode::Dependency),
                        source_error: Some(error),
                        causes: selected.cause.into_iter().collect(),
                    }],
                    influence,
                }
            },
        })
    }
}

fn source_influence(
    influence: SecurityLabels,
    selected: &LabeledSource,
    budget: &mut RecordAccounting<'_>,
    limits: &Limits,
) -> Result<SecurityLabels, ReducerError> {
    budget.value(&selected.influence.to_value(limits)?, 1)?;
    if let Some(cause) = &selected.cause {
        check_causes(std::slice::from_ref(cause), budget)?;
    }
    Ok(influence.union(&selected.influence, limits)?)
}

fn check_causes(
    causes: &[FailureCause],
    budget: &mut RecordAccounting<'_>,
) -> Result<(), ReducerError> {
    budget.collection(causes.len(), 1)?;
    for cause in causes {
        budget.text(&cause.invocation.to_string(), 2)?;
        budget.text(cause.code.as_str(), 2)?;
        if let Some(location) = &cause.location {
            budget.text(&location.to_string(), 2)?;
        }
    }
    Ok(())
}

/// Structured reducer invariant/resource failure, never a logical false result.
#[derive(Debug)]
#[non_exhaustive]
pub enum ReducerError {
    /// Duplicate edge IDs or invalid settled input/diagnostic inventory.
    InvalidPlan,
    /// Codec configuration or allocation failure.
    Codec(cbor::Error),
    /// Complete deterministic metadata allowance exhausted.
    Encoding(EncodingLimitError),
    /// Trusted influence metadata conversion failed.
    Metadata(RuntimeRecordError),
}

impl fmt::Display for ReducerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidPlan => "invalid verified reducer inventory",
            Self::Codec(_) => "reducer codec configuration failed",
            Self::Encoding(_) | Self::Metadata(_) => "reducer metadata allowance failed",
        })
    }
}

impl std::error::Error for ReducerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidPlan => None,
            Self::Codec(e) => Some(e),
            Self::Encoding(e) => Some(e),
            Self::Metadata(e) => Some(e),
        }
    }
}

impl From<cbor::Error> for ReducerError {
    fn from(e: cbor::Error) -> Self {
        Self::Codec(e)
    }
}

impl From<EncodingLimitError> for ReducerError {
    fn from(e: EncodingLimitError) -> Self {
        Self::Encoding(e)
    }
}

impl From<RuntimeRecordError> for ReducerError {
    fn from(e: RuntimeRecordError) -> Self {
        Self::Metadata(e)
    }
}
