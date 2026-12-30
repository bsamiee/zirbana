use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::{ComparisonOp, OptimizationDirection, Problem, SolveOptions, SolveOutcome, TerminationReason, VarDomain};
use rust_decimal::prelude::ToPrimitive;
use tokio::time::Instant;

use super::SearchLimits;
use crate::errors::{Interruption, PlanError};

// --- [VALUES] --------------------------------------------------------------------------

const WHOLE: u32 = 1_000;

const RESOLUTION: i128 = 100_000;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VARIABLES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Variable(usize);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Range {
    pub least: u32,
    pub most: u32,
}

impl Range {
    pub(super) const fn exactly(count: u32) -> Self { Self { least: count, most: count } }

    pub(super) const fn up_to(most: u32) -> Self { Self { least: 0, most } }

    fn map(self, count: impl Fn(u32) -> u32) -> Self { Self { least: count(self.least), most: count(self.most) } }

    fn join(self, other: Self, join: impl Fn(u32, u32) -> u32) -> Self { Self { least: join(self.least, other.least), most: join(self.most, other.most) } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Definition {
    Count,
    Any(Vec<Variable>),
    Both([Variable; 2]),
    Capped(Vec<Variable>, u32),
    LeastPart(Vec<(Vec<Variable>, u32)>),
}

impl Definition {
    fn operands(&self) -> Vec<Variable> {
        match self {
            Self::Count => Vec::new(),
            Self::Any(of) | Self::Capped(of, _) => of.clone(),
            Self::Both(of) => of.to_vec(),
            Self::LeastPart(sums) => sums.iter().flat_map(|(of, _)| of).copied().collect(),
        }
    }

    fn range(&self, domain: &Domain) -> Option<Range> {
        let is_positive = |variable: &Variable| domain.range(*variable).map(|count| count.min(1));
        let sum = |of: &[Variable]| of.iter().map(|variable| domain.range(*variable)).fold(Range::default(), |sum, next| sum.join(next, u32::saturating_add));
        match self {
            Self::Count => None,
            Self::Any(of) => Some(of.iter().map(is_positive).fold(Range::default(), |any, next| any.join(next, u32::max))),
            Self::Both(of) => Some(of.iter().map(is_positive).fold(Range::exactly(1), |both, next| both.join(next, u32::min))),
            Self::Capped(of, most) => Some(sum(of).map(|count| count.min(*most))),
            Self::LeastPart(sums) => {
                let part = |(of, whole): &(Vec<Variable>, u32)| sum(of).map(|count| u32::try_from(u64::from(count) * u64::from(WHOLE) / u64::from((*whole).max(1))).unwrap_or(WHOLE).min(WHOLE));
                Some(sums.iter().map(part).fold(Range::exactly(WHOLE), |least, next| least.join(next, u32::min)))
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Domain(Vec<Range>);

impl Domain {
    pub(super) fn range(&self, Variable(index): Variable) -> Range { self.0.get(index).copied().unwrap_or_default() }
}

// --- [ROWS]

#[derive(Debug, Clone)]
pub(super) struct Row<Limit> {
    pub limit: Limit,
    terms: Vec<(Variable, i128)>,
    bound: i128,
    is_firm: bool,
}

impl<Limit> Row<Limit> {
    pub(super) fn new(limit: Limit, terms: impl IntoIterator<Item = (Variable, i128)>, bound: i128) -> Self {
        let terms = terms.into_iter().into_grouping_map().sum().into_iter().filter(|(_, weight)| *weight != 0).sorted_unstable().collect();
        Self { limit, terms, bound, is_firm: false }
    }

    pub(super) fn refusal(limit: Limit) -> Self { Self::new(limit, [], -1) }

    pub(super) fn firm(self) -> Self { Self { is_firm: true, ..self } }

    fn sum(&self, count: impl Fn(Variable, i128) -> u32) -> i128 { self.terms.iter().map(|&(variable, weight)| weight * i128::from(count(variable, weight))).sum() }

    fn least(&self, domain: &Domain) -> i128 { self.sum(|variable, weight| if weight > 0 { domain.range(variable).least } else { domain.range(variable).most }) }

    fn most(&self, domain: &Domain) -> i128 { self.sum(|variable, weight| if weight > 0 { domain.range(variable).most } else { domain.range(variable).least }) }

    fn scale(&self) -> i128 { self.terms.iter().map(|(_, weight)| weight.abs()).chain([self.bound.abs(), 1]).max().unwrap_or(1) }

    fn room(&self, domain: &Domain) -> i128 { self.bound + self.scale() / RESOLUTION - self.least(domain) }

    pub(super) fn excess(&self, domain: &Domain) -> u64 { u64::try_from(self.least(domain) - self.bound).unwrap_or_default() }
}

// --- [PROGRAMS]

#[derive(Debug, Clone)]
struct Node {
    definition: Definition,
    dependents: Vec<Variable> = Vec::new(),
    rows: Vec<usize> = Vec::new(),
}

#[derive(Debug, Clone)]
pub(super) struct Program<Limit> {
    nodes: Vec<Node>,
    domain: Domain,
    rows: Vec<Row<Limit>>,
    alike: Vec<[Variable; 2]>,
}

impl<Limit> Program<Limit> {
    pub(super) const fn new() -> Self { Self { nodes: Vec::new(), domain: Domain(Vec::new()), rows: Vec::new(), alike: Vec::new() } }

    // --- [VARIABLES]

    fn define(&mut self, definition: Definition, range: Range) -> Variable {
        let variable = Variable(self.nodes.len());
        for Variable(index) in definition.operands() {
            self.nodes.get_mut(index).into_iter().for_each(|node| node.dependents.push(variable));
        }
        self.nodes.push(Node { definition, .. });
        self.domain.0.push(range);
        variable
    }

    fn derive(&mut self, definition: Definition) -> Variable {
        let range = definition.range(&self.domain).unwrap_or_default();
        self.define(definition, range)
    }

    pub(super) fn count(&mut self, range: Range) -> Variable { self.define(Definition::Count, range) }

    pub(super) fn any(&mut self, of: Vec<Variable>) -> Variable {
        match of.as_slice() {
            [only] if self.domain.range(*only).most <= 1 => *only,
            _ => self.derive(Definition::Any(of)),
        }
    }

    pub(super) fn both(&mut self, of: [Variable; 2]) -> Variable { self.derive(Definition::Both(of)) }

    pub(super) fn capped(&mut self, of: Vec<Variable>, most: u32) -> Variable { self.derive(Definition::Capped(of, most)) }

    pub(super) fn least_part(&mut self, sums: Vec<(Vec<Variable>, u32)>) -> Variable { self.derive(Definition::LeastPart(sums)) }

    // --- [ROWS]

    pub(super) fn limit(&mut self, rows: impl IntoIterator<Item = Row<Limit>>) {
        for row in rows.into_iter().filter(|row| row.most(&self.domain) > row.bound) {
            let index = self.rows.len();
            row.terms.iter().for_each(|&(Variable(variable), _)| self.nodes.get_mut(variable).into_iter().for_each(|node| node.rows.push(index)));
            self.rows.push(row);
        }
    }

    pub(super) fn open_in_order(&mut self, pairs: impl IntoIterator<Item = [Variable; 2]>) { self.alike.extend(pairs); }

    // --- [EVALUATION]

    pub(super) const fn domain(&self) -> &Domain { &self.domain }

    pub(super) fn refuted(&self, domain: &Domain) -> impl Iterator<Item = &Row<Limit>> { self.rows.iter().filter(|row| row.room(domain) < 0) }

    pub(super) fn narrowed(&self, domain: &Domain, ranges: impl IntoIterator<Item = (Variable, Range)>) -> Narrowed<'_, Limit> {
        let mut domain = domain.clone();
        let mut pending = ranges.into_iter().filter(|(variable, range)| domain.range(*variable) != *range).collect::<BTreeMap<_, _>>();
        let mut changed = BTreeSet::new();
        while let Some((variable, range)) = pending.pop_first() {
            domain.0.get_mut(variable.0).into_iter().for_each(|held| *held = range);
            changed.insert(variable);
            let dependents = self.nodes.get(variable.0).into_iter().flat_map(|node| &node.dependents);
            let derived = dependents.filter_map(|&dependent| Some((dependent, self.nodes.get(dependent.0)?.definition.range(&domain)?)));
            pending.extend(derived.filter(|(dependent, range)| domain.range(*dependent) != *range).collect_vec());
        }
        Narrowed { program: self, domain, changed }
    }

    pub(super) fn most(&self, domain: &Domain, variable: Variable) -> u32 {
        let Range { least, most } = domain.range(variable);
        let rows = self.nodes.get(variable.0).into_iter().flat_map(|node| &node.rows).filter_map(|&row| self.rows.get(row));
        let bounded = rows.filter_map(|row| {
            let weight = row.terms.iter().find(|(held, _)| *held == variable).map(|(_, weight)| *weight)?;
            (weight > 0).then(|| u32::try_from(row.room(domain).max(0) / weight).unwrap_or(u32::MAX).saturating_add(least))
        });
        bounded.fold(most, u32::min)
    }

    // --- [SEARCH]

    fn is_settled(&self, domain: &Domain) -> bool { iter::zip(&self.nodes, &domain.0).all(|(node, count)| node.definition != Definition::Count || count.least == count.most) }

    pub(super) fn maximize(&self, domain: &Domain, goals: impl IntoIterator<Item = BTreeMap<Variable, i128>>, limits: &mut SearchLimits) -> Result<(Domain, Option<Interruption>), PlanError> {
        if self.is_settled(domain) {
            return Ok((domain.clone(), None));
        }
        let goals = goals.into_iter().map(|goal| {
            let weighed = goal.into_iter().filter(|(_, weight)| *weight != 0).collect_vec();
            let scale = weighed.iter().map(|(_, weight)| weight.abs()).max().unwrap_or(1);
            weighed.into_iter().map(|(Variable(index), weight)| (index, ratio(weight, scale))).collect()
        });
        let (values, interruption) = Relaxation::of(self, domain).maximize(goals, limits)?;
        Ok((self.settled(domain, &values), interruption))
    }

    pub(super) fn least_violated(&self, domain: &Domain, limits: &mut SearchLimits) -> Result<Domain, PlanError> {
        let (relaxation, slacks) = Relaxation::of(self, domain).with_slacks(self, domain);
        let goals = [slacks.iter().map(|(is_used, _)| (*is_used, -1.0)).collect(), slacks.iter().map(|(_, share)| (*share, -1.0)).collect()];
        Ok(self.settled(domain, &relaxation.maximize(goals, limits)?.0))
    }

    fn settled(&self, domain: &Domain, values: &[f64]) -> Domain {
        let counts = self.nodes.iter().zip(values).enumerate().filter(|(_, (node, _))| node.definition == Definition::Count);
        self.narrowed(domain, counts.map(|(index, (_, value))| (Variable(index), Range::exactly(value.round().to_u32().unwrap_or_default())))).domain
    }
}

pub(super) struct Narrowed<'program, Limit> {
    program: &'program Program<Limit>,
    pub domain: Domain,
    pub changed: BTreeSet<Variable>,
}

impl<'program, Limit> Narrowed<'program, Limit> {
    pub(super) fn refuted(&self) -> impl Iterator<Item = &'program Row<Limit>> {
        let rows = self.changed.iter().filter_map(|variable| self.program.nodes.get(variable.0)).flat_map(|node| &node.rows).collect::<BTreeSet<_>>();
        rows.into_iter().filter_map(|&row| self.program.rows.get(row)).filter(|row| row.room(&self.domain) < 0)
    }
}

// --- [RELAXATIONS]

struct Column {
    domain: VarDomain,
    least: f64,
    most: f64,
}

impl Column {
    const fn settled(&self, value: f64) -> f64 {
        match self.domain {
            VarDomain::Real => value,
            VarDomain::Integer | VarDomain::Boolean => value.round(),
        }
    }

    fn slack(&self) -> f64 {
        match self.domain {
            VarDomain::Real => f64::from(WHOLE) / f64::from(2 * u32::from(u16::MAX)),
            VarDomain::Integer | VarDomain::Boolean => 0.0,
        }
    }
}

struct Relaxation {
    columns: Vec<Column>,
    rows: Vec<(Vec<(usize, f64)>, f64)>,
}

impl Relaxation {
    fn of<Limit>(program: &Program<Limit>, domain: &Domain) -> Self {
        let columns = program.nodes.iter().zip(&domain.0).map(|(node, &Range { least, most })| match node.definition {
            Definition::LeastPart(_) => Column { domain: VarDomain::Real, least: 0.0, most: most.into() },
            Definition::Count | Definition::Any(_) | Definition::Both(_) | Definition::Capped(..) => Column { domain: VarDomain::Integer, least: least.into(), most: most.into() },
        });
        let derived = program.nodes.iter().enumerate().flat_map(|(index, node)| -> Vec<(Vec<(usize, f64)>, f64)> {
            match &node.definition {
                Definition::Count => Vec::new(),
                Definition::Any(of) => {
                    let covering = iter::once((index, 1.0)).chain(of.iter().map(|variable| (variable.0, -1.0))).collect();
                    let implied = of.iter().map(|variable| (vec![(variable.0, 1.0), (index, -f64::from(domain.range(*variable).most))], 0.0));
                    implied.chain([(covering, 0.0)]).collect()
                }
                Definition::Both(of) => of.iter().map(|variable| (vec![(index, 1.0), (variable.0, -1.0)], 0.0)).collect(),
                Definition::Capped(of, _) => vec![(iter::once((index, 1.0)).chain(of.iter().map(|variable| (variable.0, -1.0))).collect(), 0.0)],
                Definition::LeastPart(sums) => {
                    let parts = sums.iter().map(|(of, whole)| (iter::once((index, f64::from(*whole) / f64::from(WHOLE))).chain(of.iter().map(|variable| (variable.0, -1.0))).collect(), 0.0));
                    parts.collect()
                }
            }
        });
        let alike = program.alike.iter().map(|[first, next]| (vec![(next.0, 1.0), (first.0, -1.0)], 0.0));
        let limits = program.rows.iter().map(|row| {
            let scale = row.scale();
            (row.terms.iter().map(|&(Variable(index), weight)| (index, ratio(weight, scale))).collect(), ratio(row.bound + scale / RESOLUTION / 2, scale))
        });
        Self { columns: columns.collect(), rows: limits.chain(derived).chain(alike).collect() }
    }

    fn with_slacks<Limit>(mut self, program: &Program<Limit>, domain: &Domain) -> (Self, Vec<(usize, usize)>) {
        let soft = program.rows.iter().enumerate().filter(|(_, row)| !row.is_firm && row.most(domain) > row.bound);
        let slacks = soft.map(|(index, row)| {
            let excess = ratio(row.most(domain) - row.bound, row.scale());
            let (is_used, share) = (self.columns.len(), self.columns.len() + 1);
            self.columns.extend([Column { domain: VarDomain::Integer, least: 0.0, most: 1.0 }, Column { domain: VarDomain::Real, least: 0.0, most: 1.0 }]);
            self.rows.get_mut(index).into_iter().for_each(|(terms, _)| terms.push((share, -excess)));
            self.rows.push((vec![(share, 1.0), (is_used, -1.0)], 0.0));
            (is_used, share)
        });
        let slacks = slacks.collect_vec();
        (self, slacks)
    }

    fn maximize(mut self, goals: impl IntoIterator<Item = BTreeMap<usize, f64>>, limits: &mut SearchLimits) -> Result<(Vec<f64>, Option<Interruption>), PlanError> {
        let mut goals = goals.into_iter().filter(|goal| !goal.is_empty());
        let first = goals.next().unwrap_or_default();
        let start = self.stage(&first, None, limits)?;
        goals.try_fold(start, |(values, interruption), goal| {
            let (best, reason) = self.stage(&goal, Some(values), limits)?;
            Ok((best, interruption.or(reason)))
        })
    }

    fn stage(&mut self, goal: &BTreeMap<usize, f64>, former: Option<Vec<f64>>, limits: &mut SearchLimits) -> Result<(Vec<f64>, Option<Interruption>), PlanError> {
        let started = Instant::now();
        let mut problem = Problem::new(OptimizationDirection::Maximize);
        let variables = self.columns.iter().enumerate().map(|(index, &Column { domain, least, most })| {
            let weight = goal.get(&index).copied().unwrap_or_default();
            if domain == VarDomain::Real { problem.add_var(weight, (least, most)) } else { problem.add_integer_var(weight, (least, most)) }
        });
        let variables = variables.collect_vec();
        for (terms, bound) in &self.rows {
            problem.add_constraint(terms.iter().filter_map(|&(index, weight)| Some((*variables.get(index)?, weight))), ComparisonOp::Le, *bound);
        }

        let mut options = SolveOptions::default();
        (options.time_limit, options.node_limit) = (limits.time, limits.nodes);
        options.warm_start = former.as_ref().map(|values| {
            let counts = iter::zip(&self.columns, iter::zip(variables, values.iter().copied())).filter(|(column, _)| column.domain != VarDomain::Real);
            counts.map(|(_, count)| count).collect()
        });
        let outcome = problem.solve_with(options);
        limits.time = limits.time.map(|remaining| remaining.saturating_sub(started.elapsed()));
        let outcome = outcome?;
        limits.nodes = limits.nodes.map(|remaining| remaining.saturating_sub(outcome.stats().nodes_solved));

        let interruption = interruption(outcome.termination_reason());
        let values = match (outcome, former) {
            (SolveOutcome::Solution(solution), _) => iter::zip(&self.columns, solution.iter()).map(|(column, (_, value))| column.settled(value)).collect_vec(),
            (SolveOutcome::Interrupted(_), Some(former)) => former,
            (SolveOutcome::Interrupted(_), None) => return Err(PlanError::Interrupted(interruption.unwrap_or(Interruption::Time))),
        };
        let reached = goal.iter().filter_map(|(&index, weight)| Some(f64::mul_add(weight.abs(), -self.columns.get(index)?.slack(), weight * values.get(index)?))).sum::<f64>();
        self.rows.push((goal.iter().map(|(&index, weight)| (index, -weight)).collect(), -reached));
        Ok((values, interruption))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn whole(count: usize) -> u32 { u32::try_from(count).unwrap_or(u32::MAX) }

const fn interruption(reason: TerminationReason) -> Option<Interruption> {
    match reason {
        TerminationReason::ProvenOptimal => None,
        TerminationReason::NodeLimit => Some(Interruption::Nodes),
        _ => Some(Interruption::Time),
    }
}

fn ratio(amount: i128, scale: i128) -> f64 { amount.to_f64().unwrap_or(f64::INFINITY) / scale.to_f64().unwrap_or(1.0) }
