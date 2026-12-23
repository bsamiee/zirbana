use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::{ComparisonOp, OptimizationDirection, Problem, SolutionStatus, SolveOptions, SolveOutcome, TerminationReason, Variable};
use nonempty_collections::NEVec;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use zirbana::errors::grouped;
use zirbana::reference::{Id, Kind};

use super::evidence::{Limits, Resource, Workload};
use super::model::{Demand, Eligible, Model, host_conflicts};
use crate::PlanError;
use crate::errors::{PlacementConflict, conflicts};

// --- [TYPES] ---------------------------------------------------------------------------

struct Slot<'model> {
    workload: &'model Workload,
    machine: &'model Id<{ Kind::Machine }>,
    request: &'model Demand,
    limits: &'model Limits,
    count: Variable,
    present: Variable,
    lower: usize,
    upper: u32,
}

impl<'model> Slot<'model> {
    fn new(problem: &mut Problem, (workload, request): (&'model Workload, &'model Demand), (machine, limits): (&'model Id<{ Kind::Machine }>, &'model Limits), lower: usize, upper: u32) -> Self {
        let count = match (lower, upper) {
            (0, 1) => problem.add_binary_var(0.0),
            _ => problem.add_integer_var(0.0, (f64::from(bounded(lower)), f64::from(upper))),
        };
        let present = match upper {
            1 => count,
            _ => {
                let present = problem.add_binary_var(0.0);
                problem.add_constraint([(count, 1.0), (present, -f64::from(upper))], ComparisonOp::Le, 0.0);
                problem.add_constraint([(present, 1.0), (count, -1.0)], ComparisonOp::Le, 0.0);
                present
            }
        };
        Self { workload, machine, request, limits, count, present, lower, upper }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'model> Model<'model> {
    pub(super) fn solve_component(
        &self,
        component: &BTreeSet<&'model Workload>,
        options: &mut SolveOptions,
    ) -> Result<(BTreeMap<Workload, BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>, Option<TerminationReason>), PlanError> {
        let choices = self.eligible_component(component);
        conflicts(choices.iter().filter_map(|(&workload, eligible)| Some(eligible.refusals(self.requests.get(workload)?.copies, workload))).flatten())?;
        let (assigned, termination) = match self.forced(&choices) {
            Some(assigned) => (assigned, None),
            None => self.optimized(choices, options)?,
        };
        self.admit(|workload| assigned.get(workload).into_iter().flatten().map(|(id, count)| (id, count.get())))?;
        Ok((assigned, termination))
    }

    fn forced(&self, choices: &BTreeMap<&Workload, Eligible<'model>>) -> Option<BTreeMap<Workload, BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>> {
        let assigned = choices.iter().map(|(&workload, eligible)| {
            let required = self.requests.get(workload)?.copies;
            let least = eligible.active.values().map(|(bounds, _)| *bounds.start()).fold(0, usize::saturating_add);
            let fills = eligible.total() == required;
            (fills || least == required).then(|| {
                let hosts = eligible.active.iter().filter_map(|(&machine, (bounds, _))| Some((machine.clone(), NonZero::new(if fills { *bounds.end() } else { *bounds.start() })?)));
                (workload.clone(), hosts.collect())
            })
        });
        assigned.collect()
    }

    fn optimized(
        &self,
        choices: BTreeMap<&'model Workload, Eligible<'model>>,
        options: &mut SolveOptions,
    ) -> Result<(BTreeMap<Workload, BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>, Option<TerminationReason>), PlanError> {
        let mut problem = Problem::new(OptimizationDirection::Minimize);
        let (mut retained, mut zones, mut slots) = (Vec::new(), Vec::new(), Vec::new());
        for (workload, eligible) in choices {
            let Some(request) = self.requests.get(workload) else { continue };
            let available = eligible.total();
            let own = eligible.active.into_iter().map(|(machine, (range, limits))| {
                let lower = (*range.start()).max(request.copies.saturating_sub(available - *range.end()));
                Slot::new(&mut problem, (workload, request), (machine, limits), lower, bounded(*range.end()))
            });
            let own = own.collect_vec();
            problem.add_constraint(own.iter().map(|slot| (slot.count, 1.0)), ComparisonOp::Eq, f64::from(bounded(request.copies)));
            for slot in &own {
                if let Some(&copies) = self.evidence.running.get(workload).and_then(|running| running.get(slot.machine.name())) {
                    let kept = problem.add_integer_var(0.0, (0.0, f64::from(bounded(copies).min(slot.upper))));
                    problem.add_constraint([(kept, 1.0), (slot.count, -1.0)], ComparisonOp::Le, 0.0);
                    retained.push((kept, -1.0));
                }
            }
            let domains = grouped::<_, _, Vec<_>>(own.iter().filter_map(|slot| Some((slot.limits.failure_domain.as_ref()?, [(slot.present, -1.0)]))));
            zones.extend(domains.into_values().map(|present| {
                let used = problem.add_binary_var(0.0);
                problem.add_constraint(iter::once((used, 1.0)).chain(present), ComparisonOp::Le, 0.0);
                (used, -1.0)
            }));
            slots.extend(own);
        }
        let expense = self.constrain_hosts(&mut problem, &slots)?;
        self.constrain_reach(&mut problem, &slots);
        let spread = slots.iter().map(|slot| (slot.present, -1.0)).collect();
        let (solution, termination) = optimize(problem, [retained, zones, spread], expense, options).map_err(|error| match error {
            PlanError::Solver(microlp::Error::Infeasible) => {
                let workloads = slots.iter().map(|slot| slot.workload).dedup().cloned().collect();
                NEVec::try_from_vec(workloads).map_or(error, |workloads| PlanError::Conflicts(NEVec::new(PlacementConflict::Joint(workloads))))
            }
            error => error,
        })?;
        let placed = slots.iter().filter_map(|slot| {
            let count = NonZero::new(solution.var_value(slot.count).round().to_u32()?).filter(|count| count.get() <= slot.upper)?;
            Some((slot.workload.clone(), [(slot.machine.clone(), NonZero::<usize>::try_from(count).ok()?)]))
        });
        Ok((grouped(placed), termination))
    }

    fn constrain_hosts(&self, problem: &mut Problem, slots: &[Slot<'model>]) -> Result<Vec<(Variable, f64)>, PlanError> {
        let evidence = self.evidence;
        let hosts = grouped::<_, _, Vec<_>>(slots.iter().map(|slot| (slot.machine, [slot])));
        let prices = hosts.values().filter_map(|held| held.first()).map(|slot| slot.limits.cost.as_ref()).collect::<Option<Vec<_>>>().unwrap_or_default();
        let comparable = prices.iter().map(|rate| rate.currency.to_ascii_uppercase()).all_equal() && prices.iter().all(|rate| rate.per_second >= Decimal::ZERO);
        let highest = prices.iter().map(|rate| rate.per_second).max().filter(|rate| comparable && !rate.is_zero());
        let mut refused = Vec::new();
        let (mut activation, mut expense, mut occupied) = (BTreeMap::new(), Vec::new(), BTreeSet::new());
        for (machine, held) in hosts {
            let Some(limits) = held.first().map(|slot| slot.limits) else { continue };
            let (id, pending) = (machine.name(), self.disks_pending(machine.name(), limits));
            let proxied = held.iter().filter(|slot| slot.request.proxy).collect_vec();
            let proxy = self.proxies.get(machine).filter(|_| !proxied.is_empty()).map(|proxy| &proxy.demand);
            let certain = proxy.filter(|_| proxied.iter().any(|slot| slot.lower > 0)).map(|proxy| (proxy, 1));
            refused.extend(host_conflicts(id, limits, pending, held.iter().map(|slot| (slot.request, slot.lower)).chain(certain)));
            let allocating = evidence.allocating.contains(id);
            if !allocating && held.iter().any(|slot| slot.lower > 0) {
                occupied.insert(id);
            }
            let fronting = proxy.map(|proxy| {
                let used = problem.add_binary_var(0.0);
                proxied.iter().for_each(|slot| {
                    problem.add_constraint([(slot.present, 1.0), (used, -1.0)], ComparisonOp::Le, 0.0);
                });
                problem.add_constraint(iter::once((used, 1.0)).chain(proxied.iter().map(|slot| (slot.present, -1.0))), ComparisonOp::Le, 0.0);
                (proxy, used, 1)
            });
            let cost = highest.and_then(|highest| Some(limits.cost.as_ref()?.per_second.checked_div(highest)?.as_f64())).filter(|&cost| cost > 0.0);
            if cost.is_some() || !allocating && evidence.quotas.iter().any(|quota| quota.by_machine.contains_key(id)) {
                let used = problem.add_binary_var(0.0);
                activation.insert(id, used);
                expense.extend(cost.map(|cost| (used, cost)));
                held.iter().for_each(|slot| {
                    problem.add_constraint([(slot.present, 1.0), (used, -1.0)], ComparisonOp::Le, 0.0);
                });
            }
            for resource in Resource::requested(pending) {
                let counts = held.iter().map(|slot| (slot.request, slot.count, slot.upper)).chain(fronting);
                let terms = counts.filter_map(|(request, variable, upper)| Some((variable, NonZero::new(request.demand(resource))?.get(), upper)));
                capacity(problem, terms, limits.capacity(resource).unwrap_or_default());
            }
            let ports = grouped::<_, _, Vec<_>>(held.iter().filter_map(|slot| Some((slot.request.port?, [(slot.present, 1.0)]))));
            ports.into_values().filter(|terms| terms.len() > 1).for_each(|terms| {
                problem.add_constraint(terms, ComparisonOp::Le, 1.0);
            });
        }
        refused.extend(evidence.quotas.iter().filter_map(|quota| {
            let certain = occupied.iter().filter_map(|machine| quota.by_machine.get(*machine)).map(|&charge| u128::from(charge));
            quota.conflict(certain.fold(quota.fixed(evidence), u128::saturating_add))
        }));
        conflicts(refused)?;
        for quota in &evidence.quotas {
            let remaining = quota.remaining.saturating_sub(u64::try_from(quota.fixed(evidence)).unwrap_or(u64::MAX));
            let charged = quota.by_machine.iter().filter(|(machine, _)| !evidence.allocating.contains(*machine));
            capacity(problem, charged.filter_map(|(machine, &charge)| Some((*activation.get(machine)?, NonZero::new(charge)?.get(), 1))), remaining);
        }
        Ok(expense)
    }

    fn constrain_reach(&self, problem: &mut Problem, slots: &[Slot<'model>]) {
        for edge in self.dependencies {
            for source in slots.iter().filter(|slot| *slot.workload == edge.workload) {
                let targets = slots.iter().filter(|slot| *slot.workload == edge.target && self.reachable(source.machine, slot.machine, edge.connectivity));
                problem.add_constraint(iter::once((source.present, 1.0)).chain(targets.map(|target| (target.present, -1.0))), ComparisonOp::Le, 0.0);
            }
        }
    }
}

fn bounded(copies: usize) -> u32 { u32::try_from(copies).unwrap_or(u32::MAX) }

fn capacity(problem: &mut Problem, terms: impl Iterator<Item = (Variable, u64, u32)> + Clone, limit: u64) {
    const RADIX: u32 = 1 << 18;
    let radix = u64::from(RADIX);
    for (variable, _, _) in terms.clone().filter(|(_, weight, _)| *weight > limit) {
        problem.add_constraint([(variable, 1.0)], ComparisonOp::Eq, 0.0);
    }
    let terms = terms.filter(|(_, weight, _)| *weight <= limit);
    let maximum = terms.clone().map(|(_, weight, copies)| u128::from(weight) * u128::from(copies)).fold(0, u128::saturating_add);
    let unit = terms.clone().map(|(_, weight, _)| weight).reduce(gcd).unwrap_or(1);
    let limit = limit / unit;
    let terms = terms.map(|(count, weight, upper)| (count, weight / unit, upper));
    if maximum / u128::from(unit) <= u128::from(limit) {
        return;
    }
    if let Ok(bound) = u32::try_from(limit)
        && bound <= 1_000_000
    {
        let coefficient = |weight| f64::from(u32::try_from(weight).unwrap_or(u32::MAX).min(bound + 1));
        problem.add_constraint(terms.map(|(count, weight, _)| (count, coefficient(weight))), ComparisonOp::Le, f64::from(bound));
        return;
    }
    let carry_limit = terms.clone().map(|(_, _, upper)| f64::from(upper)).sum::<f64>() + 1.0;
    let mut place = 1_u64;
    let mut carry = None;
    loop {
        let next = place.checked_mul(radix).filter(|&next| next <= limit);
        let higher = next.map(|_| problem.add_integer_var(0.0, (0.0, carry_limit)));
        let slack = problem.add_integer_var(0.0, (0.0, f64::from(RADIX - 1)));
        let digit = |value| u32::try_from(value / place % radix).unwrap_or_default();
        let digits = terms.clone().filter_map(|(count, weight, _)| Some((count, f64::from(NonZero::new(digit(weight))?.get()))));
        problem.add_constraint(digits.chain([(slack, 1.0)]).chain(carry.map(|lower| (lower, 1.0))).chain(higher.map(|upper| (upper, -f64::from(RADIX)))), ComparisonOp::Eq, f64::from(digit(limit)));
        let Some(next) = next else { break };
        carry = higher;
        place = next;
    }
}

fn gcd(left: u64, right: u64) -> u64 {
    match right {
        0 => left,
        _ => gcd(right, left % right),
    }
}

fn optimize(mut problem: Problem, integral: [Vec<(Variable, f64)>; 3], expense: Vec<(Variable, f64)>, budget: &mut SolveOptions) -> Result<(microlp::Solution, Option<TerminationReason>), PlanError> {
    let mut options = budget.clone();
    let mut objectives = integral.into_iter().map(|terms| (terms, true)).chain([(expense, false)]).filter(|(terms, _)| !terms.is_empty()).peekable();
    let mut best = None;
    loop {
        let tier_objective = objectives.next();
        options.time_limit = budget.time_limit;
        options.node_limit = budget.node_limit;
        let mut tier = problem.clone();
        let goal = tier_objective.as_ref().map(|(terms, integer)| {
            let goal = if *integer { tier.add_integer_var(1.0, (f64::NEG_INFINITY, 0.0)) } else { tier.add_var(1.0, (0.0, f64::INFINITY)) };
            tier.add_constraint(terms.iter().copied().chain([(goal, -1.0)]), ComparisonOp::Eq, 0.0);
            goal
        });
        let outcome = tier.solve_with(options.clone())?;
        let stats = outcome.stats();
        budget.time_limit = budget.time_limit.map(|remaining| remaining.saturating_sub(stats.elapsed));
        budget.node_limit = budget.node_limit.map(|remaining| remaining.saturating_sub(stats.nodes_solved));
        match outcome {
            SolveOutcome::Interrupted(search) =>
                break best.map(|solution| (solution, Some(search.termination_reason()))).ok_or_else(|| PlanError::Interrupted { reason: search.termination_reason(), stats }),
            SolveOutcome::Solution(solution) if solution.status() != SolutionStatus::Optimal || objectives.peek().is_none() => {
                let stop = (solution.status() != SolutionStatus::Optimal).then(|| solution.termination_reason());
                break Ok((solution, stop));
            }
            SolveOutcome::Solution(solution) => {
                tier_objective.into_iter().for_each(|(terms, integer)| {
                    let bound = if integer { solution.objective().round() } else { solution.objective() + options.tolerances.feasibility };
                    problem.add_constraint(terms, ComparisonOp::Le, bound);
                });
                options.warm_start = Some(solution.iter().filter(|(variable, _)| Some(*variable) != goal).collect());
                best = Some(solution);
            }
        }
    }
}
