//! Deterministic wait ordering and reverse observability.
use super::*;

pub(super) struct WaitGraph {
    pub(super) vertices: BTreeSet<WaitVertex>,
    pub(super) observed: BTreeSet<WaitVertex>,
}

impl WaitGraph {
    pub(super) fn new() -> Self {
        Self {
            vertices: BTreeSet::from([WaitVertex::Completion]),
            observed: BTreeSet::new(),
        }
    }

    pub(super) fn finish(
        self,
        mut checker: ScopeChecker<'_>,
        bindings: Vec<BindingPlan>,
        boundaries: Vec<EdgeBoundaryPlan>,
    ) -> Result<ScopeGraphPlan, ScopeVerificationError> {
        let Self { vertices, observed } = self;
        let vertices: Vec<_> = vertices.into_iter().collect();
        let indexes: BTreeMap<_, _> = vertices.iter().enumerate().map(|(i, v)| (v, i)).collect();
        let mut forward = vec![Vec::new(); vertices.len()];
        let mut reverse = vec![Vec::new(); vertices.len()];
        let mut degrees = vec![0usize; vertices.len()];
        let mut dependencies = Vec::new();
        for (from, to) in checker.dependencies {
            let from = *indexes
                .get(&from)
                .ok_or_else(|| error(K::UnknownReference))?;
            let to = *indexes.get(&to).ok_or_else(|| error(K::UnknownReference))?;
            forward[from].push(to);
            reverse[to].push(from);
            degrees[to] += 1;
            dependencies.push((from, to));
        }

        let topological_order = order(degrees, &forward, &mut checker.budget)?;
        check_live(
            &observed,
            &indexes,
            &reverse,
            checker.scope,
            &mut checker.budget,
        )?;
        Ok(ScopeGraphPlan {
            vertices,
            dependencies,
            topological_order,
            expressions: checker.expressions,
            environments: checker.environments,
            bindings,
            boundaries,
            bytes: checker.budget.bytes,
        })
    }
}

fn order(
    mut degrees: Vec<usize>,
    forward: &[Vec<usize>],
    budget: &mut Budget<'_>,
) -> Result<Vec<usize>, ScopeVerificationError> {
    let mut ready: BTreeSet<_> = degrees
        .iter()
        .enumerate()
        .filter_map(|(i, n)| (*n == 0).then_some(i))
        .collect();
    let mut topological_order = Vec::new();
    while let Some(index) = ready.pop_first() {
        budget.charge(size_of::<usize>())?;
        topological_order.push(index);
        for &next in &forward[index] {
            budget.charge(0)?;
            degrees[next] -= 1;
            if degrees[next] == 0 {
                ready.insert(next);
            }
        }
    }
    if topological_order.len() != degrees.len() {
        return Err(error(K::Cycle));
    }
    Ok(topological_order)
}

fn check_live(
    observed: &BTreeSet<WaitVertex>,
    indexes: &BTreeMap<&WaitVertex, usize>,
    reverse: &[Vec<usize>],
    fields: &ScopeFields,
    budget: &mut Budget<'_>,
) -> Result<(), ScopeVerificationError> {
    let mut live = BTreeSet::new();
    let mut pending: Vec<_> = observed
        .iter()
        .filter_map(|v| indexes.get(v).copied())
        .collect();
    while let Some(index) = pending.pop() {
        budget.charge(0)?;
        if live.insert(index) {
            pending.extend(&reverse[index]);
        }
    }
    for node in &fields.nodes {
        let index = indexes[&WaitVertex::Outcome(node.id().clone())];
        if !live.contains(&index) {
            return Err(error(K::Unobservable(node.id().clone())));
        }
    }
    Ok(())
}
