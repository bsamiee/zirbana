use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::{ComparisonOp, OptimizationDirection, Problem, SolveOptions, SolveOutcome, TerminationReason, VarDomain};
use rust_decimal::prelude::ToPrimitive;
use tokio::time::Instant;
use zirbana::reference::Address;

use super::SearchLimits;
use crate::errors::{Interruption, PlacementConflict, PlanError};

// --- [VALUES] --------------------------------------------------------------------------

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

#[derive(Debug, Clone, Default)]
struct Definition {
    most: u32,
    parts: Vec<(Vec<Variable>, u32)>,
}

impl Definition {
    fn range(&self, domain: &Domain) -> Range {
        let part = |(of, whole): &(Vec<Variable>, u32)| {
            let sum = of.iter().map(|variable| domain.range(*variable)).fold(Range::default(), |sum, next| sum.join(next, u32::saturating_add));
            sum.map(|count| u32::try_from(u64::from(count) * u64::from(self.most) / u64::from((*whole).max(1))).unwrap_or(u32::MAX))
        };
        self.parts.iter().map(part).fold(Range::exactly(self.most), |least, next| least.join(next, u32::min))
    }

    const fn is_derived(&self) -> bool { !self.parts.is_empty() }

    fn rows(&self, index: usize, domain: &Domain) -> impl Iterator<Item = (Vec<(usize, f64)>, f64)> {
        let covering = self.parts.iter().map(move |(of, whole)| {
            let share = f64::from(*whole) / f64::from(self.most.max(1));
            (iter::once((index, share)).chain(of.iter().map(|variable| (variable.0, -1.0))).collect(), 0.0)
        });
        let indicated = if let ([(of, _)], 1) = (self.parts.as_slice(), self.most) { of.as_slice() } else { &[] };
        covering.chain(indicated.iter().map(move |variable| (vec![(variable.0, 1.0), (index, -f64::from(domain.range(*variable).most))], 0.0)))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Domain(Vec<Range>);

impl Domain {
    pub(super) fn range(&self, Variable(index): Variable) -> Range { self.0.get(index).copied().unwrap_or_default() }
}

// --- [ROWS]

pub(super) struct Row<'held> {
    pub counts: Option<&'held Address>,
    terms: Vec<(Variable, i128)>,
    bound: i128,
    refusal: Box<dyn Fn(&Domain, u64) -> PlacementConflict + 'held>,
}

impl<'held> Row<'held> {
    pub(super) fn new(terms: impl IntoIterator<Item = (Variable, i128)>, bound: i128, refusal: impl Fn(&Domain, u64) -> PlacementConflict + 'held) -> Self {
        let terms = terms.into_iter().into_grouping_map().sum().into_iter().filter(|(_, weight)| *weight != 0).sorted_unstable().collect();
        Self { counts: None, terms, bound, refusal: Box::new(refusal) }
    }

    pub(super) fn stated(terms: impl IntoIterator<Item = (Variable, i128)>, bound: i128, conflict: PlacementConflict) -> Self { Self::new(terms, bound, move |_, _| conflict.clone()) }

    pub(super) fn counting(self, workload: &'held Address) -> Self { Self { counts: Some(workload), ..self } }

    pub(super) fn conflict(&self, domain: &Domain) -> PlacementConflict { (self.refusal)(domain, u64::try_from(self.least(domain) - self.bound).unwrap_or_default()) }

    fn sum(&self, count: impl Fn(Variable, i128) -> u32) -> i128 { self.terms.iter().map(|&(variable, weight)| weight * i128::from(count(variable, weight))).sum() }

    fn least(&self, domain: &Domain) -> i128 { self.sum(|variable, weight| if weight > 0 { domain.range(variable).least } else { domain.range(variable).most }) }

    fn most(&self, domain: &Domain) -> i128 { self.sum(|variable, weight| if weight > 0 { domain.range(variable).most } else { domain.range(variable).least }) }

    fn scale(&self) -> i128 { self.terms.iter().map(|(_, weight)| weight.abs()).chain([self.bound.abs(), 1]).max().unwrap_or(1) }

    fn room(&self, domain: &Domain) -> i128 { self.bound + self.scale() / RESOLUTION - self.least(domain) }
}

// --- [PROGRAMS]

#[derive(Debug, Clone)]
struct Node {
    definition: Definition,
    dependents: Vec<Variable> = Vec::new(),
    rows: Vec<usize> = Vec::new(),
}

pub(super) struct Program<'held> {
    nodes: Vec<Node>,
    domain: Domain,
    rows: Vec<Row<'held>>,
    alike: Vec<[Variable; 2]>,
}

impl<'held> Program<'held> {
    pub(super) const fn new() -> Self { Self { nodes: Vec::new(), domain: Domain(Vec::new()), rows: Vec::new(), alike: Vec::new() } }

    // --- [VARIABLES]

    fn define(&mut self, definition: Definition, range: Range) -> Variable {
        let variable = Variable(self.nodes.len());
        for Variable(index) in definition.parts.iter().flat_map(|(of, _)| of) {
            self.nodes.get_mut(*index).into_iter().for_each(|node| node.dependents.push(variable));
        }
        self.nodes.push(Node { definition, .. });
        self.domain.0.push(range);
        variable
    }

    pub(super) fn count(&mut self, range: Range) -> Variable { self.define(Definition::default(), range) }

    pub(super) fn least(&mut self, most: u32, parts: Vec<(Vec<Variable>, u32)>) -> Variable {
        let definition = Definition { most, parts };
        let range = definition.range(&self.domain);
        self.define(definition, range)
    }

    pub(super) fn any(&mut self, of: Vec<Variable>) -> Variable {
        match of.as_slice() {
            [only] if self.domain.range(*only).most <= 1 => *only,
            _ => self.least(1, vec![(of, 1)]),
        }
    }

    // --- [ROWS]

    pub(super) fn limit(&mut self, rows: impl IntoIterator<Item = Row<'held>>) {
        for row in rows.into_iter().filter(|row| row.most(&self.domain) > row.bound) {
            let index = self.rows.len();
            row.terms.iter().for_each(|&(Variable(variable), _)| self.nodes.get_mut(variable).into_iter().for_each(|node| node.rows.push(index)));
            self.rows.push(row);
        }
    }

    pub(super) fn open_in_order(&mut self, pairs: impl IntoIterator<Item = [Variable; 2]>) { self.alike.extend(pairs); }

    // --- [EVALUATION]

    pub(super) const fn domain(&self) -> &Domain { &self.domain }

    pub(super) fn refuted(&self, domain: &Domain) -> impl Iterator<Item = &Row<'held>> { self.rows.iter().filter(|row| row.room(domain) < 0) }

    pub(super) fn narrowed(&self, domain: &Domain, ranges: impl IntoIterator<Item = (Variable, Range)>) -> (Domain, Option<&Row<'held>>) {
        let mut domain = domain.clone();
        let mut pending = ranges.into_iter().filter(|(variable, range)| domain.range(*variable) != *range).collect::<BTreeMap<_, _>>();
        let mut touched = BTreeSet::<&usize>::new();
        while let Some((variable, range)) = pending.pop_first() {
            domain.0.get_mut(variable.0).into_iter().for_each(|held| *held = range);
            let node = self.nodes.get(variable.0);
            touched.extend(node.into_iter().flat_map(|node| &node.rows));
            let dependents = node.into_iter().flat_map(|node| &node.dependents);
            let derived = dependents.filter_map(|&dependent| Some((dependent, self.nodes.get(dependent.0)?.definition.range(&domain))));
            pending.extend(derived.filter(|(dependent, range)| domain.range(*dependent) != *range).collect_vec());
        }
        let refuted = touched.into_iter().filter_map(|&row| self.rows.get(row)).find(|row| row.room(&domain) < 0);
        (domain, refuted)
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

    pub(super) fn maximize(&self, domain: &Domain, goals: impl IntoIterator<Item = BTreeMap<Variable, i128>>, limits: &mut SearchLimits) -> Result<(Domain, Option<Interruption>), PlanError> {
        if iter::zip(&self.nodes, &domain.0).all(|(node, count)| node.definition.is_derived() || count.least == count.most) {
            return Ok((domain.clone(), None));
        }
        let is_open = |variable: &Variable| domain.range(*variable).least < domain.range(*variable).most;
        let goals = goals.into_iter().map(|goal| {
            let scale = goal.values().map(|weight| weight.abs()).max().unwrap_or(1);
            goal.into_iter().filter(|(variable, weight)| *weight != 0 && is_open(variable)).map(|(Variable(index), weight)| (index, ratio(weight, scale))).collect()
        });
        let (values, interruption) = Relaxation::of(self, domain).maximize(goals, limits)?;
        Ok((self.settled(domain, &values), interruption))
    }

    pub(super) fn least_violated(&self, domain: &Domain, limits: &mut SearchLimits) -> Result<Domain, PlanError> {
        let mut relaxation = Relaxation::of(self, domain);
        let soft = self.rows.iter().enumerate().filter(|(_, row)| row.counts.is_none() && row.most(domain) > row.bound);
        let slacks = soft.map(|(index, row)| relaxation.slacken(index, ratio(row.most(domain) - row.bound, row.scale())));
        let slacks: (Vec<_>, Vec<_>) = slacks.unzip();
        let goals = <[_; 2]>::from(slacks).map(|slacks| slacks.into_iter().map(|slack| (slack, -1.0)).collect());
        Ok(self.settled(domain, &relaxation.maximize(goals, limits)?.0))
    }

    fn settled(&self, domain: &Domain, values: &[f64]) -> Domain {
        let counts = iter::zip(&self.nodes, values).enumerate().filter(|(_, (node, _))| !node.definition.is_derived());
        self.narrowed(domain, counts.map(|(index, (_, value))| (Variable(index), Range::exactly(value.to_u32().unwrap_or_default())))).0
    }
}

// --- [RELAXATIONS]

struct Relaxation {
    columns: Vec<(VarDomain, Range)>,
    rows: Vec<(Vec<(usize, f64)>, f64)>,
}

impl Relaxation {
    fn of(program: &Program<'_>, domain: &Domain) -> Self {
        let limits = program.rows.iter().map(|row| {
            let scale = row.scale();
            (row.terms.iter().map(|&(Variable(index), weight)| (index, ratio(weight, scale))).collect(), ratio(row.bound + scale / RESOLUTION / 2, scale))
        });
        let derived = program.nodes.iter().enumerate().flat_map(|(index, node)| node.definition.rows(index, domain));
        let alike = program.alike.iter().map(|[first, next]| (vec![(next.0, 1.0), (first.0, -1.0)], 0.0));
        Self { columns: domain.0.iter().map(|&range| (VarDomain::Integer, range)).collect(), rows: limits.chain(derived).chain(alike).collect() }
    }

    fn slacken(&mut self, row: usize, excess: f64) -> (usize, usize) {
        let (is_used, share) = (self.columns.len(), self.columns.len() + 1);
        self.columns.extend([VarDomain::Integer, VarDomain::Real].map(|domain| (domain, Range::up_to(1))));
        self.rows.get_mut(row).into_iter().for_each(|(terms, _)| terms.push((share, -excess)));
        self.rows.push((vec![(share, 1.0), (is_used, -1.0)], 0.0));
        (is_used, share)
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
        let variables = self.columns.iter().enumerate().map(|(index, &(domain, Range { least, most }))| {
            let add = if domain == VarDomain::Real { Problem::add_var } else { Problem::add_integer_var };
            add(&mut problem, goal.get(&index).copied().unwrap_or_default(), (least.into(), most.into()))
        });
        let variables = variables.collect_vec();
        for (terms, bound) in &self.rows {
            problem.add_constraint(terms.iter().filter_map(|&(index, weight)| Some((*variables.get(index)?, weight))), ComparisonOp::Le, *bound);
        }

        let mut options = SolveOptions::default();
        (options.time_limit, options.node_limit) = (limits.time, limits.nodes);
        options.warm_start = former.as_ref().map(|values| iter::zip(variables, values.iter().copied()).collect());
        let outcome = problem.solve_with(options);
        limits.time = limits.time.map(|remaining| remaining.saturating_sub(started.elapsed()));
        let outcome = outcome?;
        limits.nodes = limits.nodes.map(|remaining| remaining.saturating_sub(outcome.stats().nodes_solved));

        let interruption = interruption(outcome.termination_reason());
        let values = match (outcome, former) {
            (SolveOutcome::Solution(solution), _) => {
                let solved = iter::zip(&self.columns, solution.iter());
                solved.map(|((domain, _), (_, value))| if *domain == VarDomain::Real { value } else { value.round() }).collect_vec()
            }
            (SolveOutcome::Interrupted(_), Some(former)) => former,
            (SolveOutcome::Interrupted(_), None) => return Err(PlanError::Interrupted(interruption.unwrap_or(Interruption::Time))),
        };
        let reached = goal.iter().filter_map(|(&index, weight)| Some(weight * values.get(index)?)).sum::<f64>();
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
