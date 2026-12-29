use core::iter;
use std::collections::BTreeMap;

use itertools::Itertools;
use microlp::{ComparisonOp, OptimizationDirection, Problem, SolveOptions, SolveOutcome, TerminationReason, VarDomain};
use rust_decimal::prelude::ToPrimitive;
use tokio::time::Instant;

use crate::PlanError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VARIABLES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Variable(usize);

#[derive(Clone, Copy)]
struct Bounds {
    domain: VarDomain,
    least: u32,
    most: u32,
}

#[derive(Clone, Copy)]
struct Slack {
    is_used: Variable,
    share: Variable,
}

// --- [CONSTRAINTS]

struct Constraint {
    terms: Vec<(Variable, f64)>,
    comparison: ComparisonOp,
    bound: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Hardness {
    Hard,
    Soft,
}

// --- [SOLUTIONS]

#[derive(Default)]
pub(super) struct Objective {
    pub weights: BTreeMap<Variable, f64>,
    pub node_limit: Option<u64> = None,
}

pub(super) struct Solution {
    values: Vec<f64>,
    pub termination: Option<TerminationReason>,
}

impl Solution {
    pub(super) fn count(&self, Variable(index): Variable) -> usize { self.values.get(index).and_then(|value| value.round().to_usize()).unwrap_or_default() }
}

// --- [PROGRAMS]

pub(super) struct Program {
    hardness: Hardness,
    exact: i128,
    variables: Vec<Bounds> = Vec::new(),
    constraints: Vec<Constraint> = Vec::new(),
    slacks: Vec<Slack> = Vec::new(),
}

impl Program {
    pub(super) fn new(hardness: Hardness) -> Self {
        let SolveOptions { int_tol, tolerances, .. } = SolveOptions::default();
        Self { hardness, exact: ((1.0 - tolerances.feasibility) / int_tol).to_i128().unwrap_or_default(), .. }
    }

    // --- [VARIABLES]

    fn variable(&mut self, domain: VarDomain, least: u32, most: u32) -> Variable {
        self.variables.push(Bounds { domain, least, most });
        Variable(self.variables.len() - 1)
    }

    pub(super) fn count(&mut self, least: u32, most: u32) -> Variable { self.variable(VarDomain::Integer, least, most) }

    pub(super) fn choice(&mut self) -> Variable { self.count(0, 1) }

    fn slack(&mut self) -> Variable {
        let (is_used, share) = (self.choice(), self.variable(VarDomain::Real, 0, 1));
        self.implies(share, [is_used]);
        self.slacks.push(Slack { is_used, share });
        share
    }

    // --- [CONSTRAINTS]

    fn constrain(&mut self, terms: impl IntoIterator<Item = (Variable, i128)>, comparison: ComparisonOp, bound: i128) {
        let number = |units: i128| units.to_f64().unwrap_or(f64::INFINITY);
        let terms = terms.into_iter().filter(|(_, weight)| *weight != 0).map(|(variable, weight)| (variable, number(weight))).collect();
        self.constraints.push(Constraint { terms, comparison, bound: number(bound) });
    }

    pub(super) fn equals(&mut self, variables: impl IntoIterator<Item = Variable>, total: i128) { self.constrain(variables.into_iter().map(|variable| (variable, 1)), ComparisonOp::Eq, total); }

    pub(super) fn implies(&mut self, chosen: Variable, any: impl IntoIterator<Item = Variable>) {
        self.constrain(iter::once((chosen, 1)).chain(any.into_iter().map(|variable| (variable, -1))), ComparisonOp::Le, 0);
    }

    pub(super) fn indicate(&mut self, count: Variable, most: u32) -> Variable {
        match most {
            1 => count,
            _ => {
                let is_positive = self.choice();
                self.constrain([(count, 1), (is_positive, -i128::from(most))], ComparisonOp::Le, 0);
                self.implies(is_positive, [count]);
                is_positive
            }
        }
    }

    pub(super) fn largest(&self, terms: &[(Variable, i128)]) -> i128 { terms.iter().filter_map(|&(Variable(index), weight)| Some(weight.max(0) * i128::from(self.variables.get(index)?.most))).sum() }

    pub(super) fn at_most(&mut self, terms: &[(Variable, i128)], bound: i128) {
        let excess = self.largest(terms) - bound;
        let relief = i128::from(self.hardness == Hardness::Soft) * excess;
        match excess {
            ..=0 => (),
            _ if terms.iter().map(|(_, weight)| weight.abs()).sum::<i128>() + relief <= self.exact => {
                let relieved = (relief > 0).then(|| (self.slack(), -relief));
                self.constrain(terms.iter().copied().chain(relieved), ComparisonOp::Le, bound);
            }
            _ => self.at_most_by_digits(terms, bound),
        }
    }

    fn at_most_by_digits(&mut self, terms: &[(Variable, i128)], bound: i128) {
        let digits = match terms.iter().fold(0_i128, |bits, (_, weight)| bits | weight).trailing_zeros() {
            0 => (self.exact / (terms.len() as i128 + 1)).max(2).ilog2(),
            shared => shared,
        };
        let unit = 1_i128 << digits;
        let low = terms.iter().map(|&(variable, weight)| (variable, weight & (unit - 1))).collect_vec();
        let room = bound & (unit - 1);
        let over = self.largest(&low) - room;
        let carried = (over > 0).then(|| {
            let carry = self.count(0, u32::try_from(((over - 1) >> digits) + 1).unwrap_or(u32::MAX));
            self.constrain(low.into_iter().chain([(carry, -unit)]), ComparisonOp::Le, room);
            (carry, 1)
        });
        let high = terms.iter().map(|&(variable, weight)| (variable, weight >> digits)).filter(|(_, weight)| *weight != 0);
        self.at_most(&high.chain(carried).collect_vec(), bound >> digits);
    }

    // --- [SEARCH]

    pub(super) fn solve(mut self, objectives: impl IntoIterator<Item = Objective>, budget: &mut SolveOptions) -> Result<Solution, PlanError> {
        let mut objectives = objectives.into_iter();
        let feasible = self.minimize(objectives.next().unwrap_or_default(), None, budget)?;
        objectives.try_fold(feasible, |best, objective| self.minimize(objective, Some(best), budget))
    }

    pub(super) fn relieve(mut self, node_factor: usize, budget: &mut SolveOptions) -> Result<Solution, PlanError> {
        let used = self.slacks.iter().map(|slack| (slack.is_used, 1.0)).collect::<BTreeMap<_, _>>();
        let shares = self.slacks.iter().map(|slack| (slack.share, 1.0)).collect::<BTreeMap<_, _>>();
        self.constrain(used.keys().map(|&is_used| (is_used, 1)), ComparisonOp::Ge, 1);
        let node_limit = u64::try_from(node_factor.saturating_mul(shares.len())).ok();
        self.solve([Objective { weights: used, .. }, Objective { weights: shares, node_limit }], budget)
    }

    fn minimize(&mut self, Objective { weights, node_limit }: Objective, best: Option<Solution>, budget: &mut SolveOptions) -> Result<Solution, PlanError> {
        let started = Instant::now();
        let mut problem = Problem::new(OptimizationDirection::Minimize);
        let variables = self.variables.iter().enumerate().map(|(index, &Bounds { domain, least, most })| {
            let (weight, range) = (weights.get(&Variable(index)).copied().unwrap_or_default(), (least.into(), most.into()));
            if domain == VarDomain::Real { problem.add_var(weight, range) } else { problem.add_integer_var(weight, range) }
        });
        let variables = variables.collect_vec();
        for Constraint { terms, comparison, bound } in &self.constraints {
            problem.add_constraint(terms.iter().filter_map(|&(Variable(index), weight)| Some((*variables.get(index)?, weight))), *comparison, *bound);
        }

        let (mut options, exact) = (budget.clone(), SolveOptions::default());
        options.int_tol = options.int_tol.min(exact.int_tol);
        options.tolerances.feasibility = options.tolerances.feasibility.min(exact.tolerances.feasibility);
        options.node_limit = iter::chain(budget.node_limit, node_limit).min();
        options.warm_start = best.as_ref().map(|best| iter::zip(variables, best.values.iter().copied()).collect());
        let outcome = problem.solve_with(options);
        budget.time_limit = budget.time_limit.map(|remaining| remaining.saturating_sub(started.elapsed()));

        let outcome = outcome?;
        let (stats, reason) = (outcome.stats(), outcome.termination_reason());
        budget.node_limit = budget.node_limit.map(|remaining| remaining.saturating_sub(stats.nodes_solved));
        let interrupted = (reason != TerminationReason::ProvenOptimal).then_some(reason);
        let solution = match (outcome, best) {
            (SolveOutcome::Solution(solution), best) => {
                let termination = best.and_then(|best| best.termination).or(interrupted);
                Ok(Solution { values: solution.iter().map(|(_, value)| value).collect(), termination })
            }
            (SolveOutcome::Interrupted(_), Some(best)) => Ok(Solution { termination: best.termination.or(interrupted), ..best }),
            (SolveOutcome::Interrupted(_), None) => Err(PlanError::Interrupted { reason, stats }),
        }?;
        let reached = weights.iter().filter_map(|(&Variable(index), weight)| Some(weight * solution.values.get(index)?.round())).sum::<f64>();
        self.constraints.push(Constraint { terms: weights.into_iter().collect(), comparison: ComparisonOp::Le, bound: reached });
        Ok(solution)
    }
}
