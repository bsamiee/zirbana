use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::{ComparisonOp, OptimizationDirection, Problem, SolutionStatus, SolveOptions, SolveOutcome, TerminationReason, Variable};
use nonempty_collections::{IntoIteratorExt, NEVec, NonEmptyIterator};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use zirbana::errors::grouped;
use zirbana::reference::{Id, Kind};

use super::evidence::Workload;
use super::model::{Demand, Eligible, Model};
use crate::PlanError;
use crate::errors::{PlacementConflict, none};

// --- [TYPES] ---------------------------------------------------------------------------

struct Slot<'model> {
    demand: &'model Demand,
    machine: &'model Id<{ Kind::Machine }>,
    count: Variable,
    present: Variable,
    lower: usize,
    upper: u32,
}

impl<'model> Slot<'model> {
    fn new(problem: &mut Problem, demand: &'model Demand, machine: &'model Id<{ Kind::Machine }>, lower: usize, upper: u32) -> Self {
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
        Self { demand, machine, count, present, lower, upper }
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
        none(choices.iter().filter_map(|(workload, eligible)| Some(eligible.refusals(self.workloads.get(workload)?))).flatten()).map_err(PlanError::Conflicts)?;
        let (assigned, termination) = match self.forced(&choices) {
            Some(assigned) => (assigned, None),
            None => self.optimized(choices, options)?,
        };
        self.admit(&assigned)?;
        Ok((assigned, termination))
    }

    fn forced(&self, choices: &BTreeMap<&Workload, Eligible<'model>>) -> Option<BTreeMap<Workload, BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>> {
        let assigned = choices.iter().map(|(&workload, eligible)| {
            let required = self.workloads.get(workload)?.copies;
            let least = eligible.active.values().map(|bounds| *bounds.start()).fold(0, usize::saturating_add);
            let fills = eligible.total() == required;
            (fills || least == required).then(|| {
                let hosts = eligible.active.iter().filter_map(|(&machine, bounds)| Some((machine.clone(), NonZero::new(if fills { *bounds.end() } else { *bounds.start() })?)));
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
            let Some(demand) = self.workloads.get(workload) else { continue };
            let available = eligible.total();
            let own = eligible.active.into_iter().map(|(machine, range)| {
                let lower = (*range.start()).max(demand.copies.saturating_sub(available - *range.end()));
                Slot::new(&mut problem, demand, machine, lower, bounded(*range.end()))
            });
            let own = own.collect_vec();
            problem.add_constraint(own.iter().map(|slot| (slot.count, 1.0)), ComparisonOp::Eq, f64::from(bounded(demand.copies)));
            for slot in &own {
                if let Some(&copies) = self.evidence.running.get(workload).and_then(|running| running.get(slot.machine.name())) {
                    let kept = problem.add_integer_var(0.0, (0.0, f64::from(bounded(copies).min(slot.upper))));
                    problem.add_constraint([(kept, 1.0), (slot.count, -1.0)], ComparisonOp::Le, 0.0);
                    retained.push((kept, -1.0));
                }
            }
            let domain = |slot: &Slot<'_>| self.evidence.machines.get(slot.machine.name())?.failure_domain.as_ref();
            let domains = grouped::<_, _, Vec<_>>(own.iter().filter_map(|slot| Some((domain(slot)?, [(slot.present, -1.0)]))));
            zones.extend(domains.into_values().map(|present| {
                let used = problem.add_binary_var(0.0);
                problem.add_constraint(iter::once((used, 1.0)).chain(present), ComparisonOp::Le, 0.0);
                (used, -1.0)
            }));
            slots.extend(own);
        }
        let expense = self.constrain_hosts(&mut problem, &slots)?;
        for edge in self.constraints() {
            for source in slots.iter().filter(|slot| slot.demand.workload == edge.workload) {
                let targets = slots.iter().filter(|slot| slot.demand.workload == edge.target && self.reachable(source.machine, slot.machine, edge.connectivity));
                problem.add_constraint(iter::once((source.present, 1.0)).chain(targets.map(|target| (target.present, -1.0))), ComparisonOp::Le, 0.0);
            }
        }
        let spread = slots.iter().map(|slot| (slot.present, -1.0)).collect();
        let (solution, termination) = optimize(problem, [retained, zones, spread], expense, options).map_err(|error| match error {
            PlanError::Solver(microlp::Error::Infeasible) => {
                let requested = slots.iter().map(|slot| &slot.demand.workload).filter(|workload| self.workloads.requested.contains_key(*workload)).dedup().cloned();
                requested.try_into_nonempty_iter().map_or(error, |workloads| PlanError::Conflicts(NEVec::new(PlacementConflict::Joint(workloads.collect()))))
            }
            error => error,
        })?;
        let placed = slots.iter().filter_map(|slot| {
            let count = NonZero::new(solution.var_value(slot.count).round().to_u32()?).filter(|count| count.get() <= slot.upper)?;
            Some((slot.demand.workload.clone(), [(slot.machine.clone(), NonZero::<usize>::try_from(count).ok()?)]))
        });
        Ok((grouped(placed), termination))
    }

    fn constrain_hosts(&self, problem: &mut Problem, slots: &[Slot<'model>]) -> Result<Vec<(Variable, f64)>, PlanError> {
        let evidence = self.evidence;
        let requested = slots.iter().filter(|slot| self.workloads.requested.contains_key(&slot.demand.workload));
        let hosts = grouped::<_, _, Vec<_>>(requested.map(|slot| (slot.machine, [slot])));
        let hosts = hosts.into_iter().filter_map(|(machine, held)| Some((machine, evidence.machines.get(machine.name())?, held))).collect_vec();
        let prices = hosts.iter().map(|(_, limits, _)| limits.cost.as_ref()).collect::<Option<Vec<_>>>().unwrap_or_default();
        let comparable = prices.iter().map(|rate| rate.currency.to_ascii_uppercase()).all_equal() && prices.iter().all(|rate| rate.per_second >= Decimal::ZERO);
        let highest = prices.iter().map(|rate| rate.per_second).max().filter(|rate| comparable && !rate.is_zero());
        let certain =
            hosts.iter().filter(|(machine, _, held)| !evidence.allocating.contains(machine.name()) && held.iter().any(|slot| slot.lower > 0)).map(|(machine, ..)| machine.name()).collect_vec();
        let quotas = evidence.quotas.iter().filter_map(|quota| {
            let used = certain.iter().filter_map(|&machine| quota.by_machine.get(machine)).map(|&charge| u128::from(charge));
            quota.conflict(used.fold(quota.fixed(evidence), u128::saturating_add))
        });
        let exceeded = hosts.iter().flat_map(|(machine, limits, held)| {
            let proxy = self.proxy(machine).filter(|_| held.iter().any(|slot| slot.demand.proxied && slot.lower > 0));
            self.host_conflicts(machine, limits, held.iter().map(|slot| (slot.demand, slot.lower)).chain(proxy.map(|proxy| (proxy, 1)))).collect_vec()
        });
        none(exceeded.chain(quotas)).map_err(PlanError::Conflicts)?;

        let (mut activation, mut expense) = (BTreeMap::new(), Vec::new());
        for (machine, limits, held) in &hosts {
            let proxied = held.iter().filter(|slot| slot.demand.proxied).collect_vec();
            let fronting = self.proxy(machine).filter(|_| !proxied.is_empty()).map(|proxy| {
                let used = problem.add_binary_var(0.0);
                proxied.iter().for_each(|slot| {
                    problem.add_constraint([(slot.present, 1.0), (used, -1.0)], ComparisonOp::Le, 0.0);
                });
                problem.add_constraint(iter::once((used, 1.0)).chain(proxied.iter().map(|slot| (slot.present, -1.0))), ComparisonOp::Le, 0.0);
                (proxy, used)
            });
            let charged = !evidence.allocating.contains(machine.name()) && evidence.quotas.iter().any(|quota| quota.by_machine.contains_key(machine.name()));
            let unpaid = highest.filter(|_| self.neighbors(machine).next().is_none());
            let cost = unpaid.and_then(|rate| Some(limits.cost.as_ref()?.per_second.checked_div(rate)?.as_f64())).filter(|&cost| cost > 0.0);
            if charged || cost.is_some() {
                let used = problem.add_binary_var(0.0);
                activation.insert(machine.name(), used);
                expense.extend(cost.map(|cost| (used, cost)));
                held.iter().for_each(|slot| {
                    problem.add_constraint([(slot.present, 1.0), (used, -1.0)], ComparisonOp::Le, 0.0);
                });
            }
            for resource in self.measured(machine, limits) {
                let terms = held.iter().map(|slot| (slot.count, slot.demand)).chain(fronting.map(|(proxy, used)| (used, proxy)));
                capacity(problem, terms.map(|(variable, demand)| (variable, demand.amount(resource))), self.available(machine, limits, resource));
            }
            let ports = grouped::<_, _, Vec<_>>(held.iter().filter_map(|slot| Some((slot.demand.port?, [(slot.present, 1.0)]))));
            ports.into_values().filter(|terms| terms.len() > 1).for_each(|terms| {
                problem.add_constraint(terms, ComparisonOp::Le, 1.0);
            });
        }
        for quota in &evidence.quotas {
            let charged = quota.by_machine.iter().filter(|(machine, _)| !evidence.allocating.contains(*machine));
            let remaining = u128::from(quota.remaining).saturating_sub(quota.fixed(evidence));
            capacity(problem, charged.filter_map(|(machine, &charge)| Some((*activation.get(machine)?, charge))), u64::try_from(remaining).unwrap_or_default());
        }
        Ok(expense)
    }
}

fn bounded(copies: usize) -> u32 { u32::try_from(copies).unwrap_or(u32::MAX) }

fn capacity(problem: &mut Problem, terms: impl Iterator<Item = (Variable, u64)> + Clone, limit: u64) {
    const PRECISION: u64 = 1_000_000;
    let terms = terms.filter_map(|(variable, weight)| Some((variable, NonZero::new(weight)?)));
    let Some(shared) = terms.clone().map(|(_, weight)| weight).reduce(gcd) else { return };
    let scale = NonZero::new((limit / shared).div_ceil(PRECISION)).unwrap_or(NonZero::<u64>::MIN);
    let bound = bounded_units(limit / shared / scale);
    let units = |weight: NonZero<u64>| f64::from(bounded_units((weight.get() / shared).div_ceil(scale.get())).min(bound + 1));
    problem.add_constraint(terms.map(|(variable, weight)| (variable, units(weight))), ComparisonOp::Le, f64::from(bound));
}

fn bounded_units(units: u64) -> u32 { u32::try_from(units).unwrap_or(u32::MAX) }

fn gcd(left: NonZero<u64>, right: NonZero<u64>) -> NonZero<u64> { NonZero::new(left.get() % right).map_or(right, |rest| gcd(right, rest)) }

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
