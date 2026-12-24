use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use microlp::{ComparisonOp, OptimizationDirection, Problem, Solution, SolutionStatus, SolveOptions, SolveOutcome, TerminationReason, Variable};
use nonempty_collections::{IntoIteratorExt, NEVec, NonEmptyIterator};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use strum::VariantArray;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};

use super::evidence::{Limits, Resource};
use super::model::{Demand, Eligible, Model};
use crate::PlanError;
use crate::errors::{PlacementConflict, none};

// --- [TYPES] ---------------------------------------------------------------------------

struct Slot<'model> {
    demand: &'model Demand,
    machine: &'model Id<{ Kind::Machine }>,
    count: Variable,
    present: Variable,
    least: usize,
    most: u32,
}

impl<'model> Slot<'model> {
    fn new(problem: &mut Problem, demand: &'model Demand, machine: &'model Id<{ Kind::Machine }>, least: usize, most: u32) -> Self {
        let count = match (least, most) {
            (0, 1) => problem.add_binary_var(0.0),
            _ => problem.add_integer_var(0.0, (f64::from(bounded(least)), f64::from(most))),
        };
        let present = match most {
            1 => count,
            _ => {
                let present = problem.add_binary_var(0.0);
                problem.add_constraint([(count, 1.0), (present, -f64::from(most))], ComparisonOp::Le, 0.0);
                implies(problem, present, [count]);
                present
            }
        };
        Self { demand, machine, count, present, least, most }
    }
}

pub(super) struct Program<'model> {
    model: Model<'model>,
    problem: Problem,
    slots: Vec<Slot<'model>>,
}

impl<'model> Program<'model> {
    pub(super) fn new(model: Model<'model>, members: &[Eligible<'model>]) -> Self {
        let mut problem = Problem::new(OptimizationDirection::Minimize);
        let slots = members.iter().flat_map(|eligible| {
            let demand = eligible.demand;
            let slots = eligible.active.iter().map(|(&machine, copies)| Slot::new(&mut problem, demand, machine, eligible.least(copies), bounded(*copies.end()))).collect_vec();
            problem.add_constraint(slots.iter().map(|slot| (slot.count, 1.0)), ComparisonOp::Eq, f64::from(bounded(demand.copies)));
            slots
        });
        let slots = slots.collect();
        Self { model, problem, slots }
    }

    pub(super) fn solve(mut self, options: &mut SolveOptions) -> Result<(Vec<Demand>, Option<TerminationReason>), PlanError> {
        let certain = self.slots.iter().filter(|slot| slot.least > 0).map(|slot| (slot.demand, slot.machine, slot.least));
        none(self.model.overcommitted(certain)).map_err(PlanError::Conflicts)?;
        self.connect();
        let expense = self.occupy();
        let objectives = [self.retention(), self.separation(), self.slots.iter().map(|slot| (slot.present, -1.0)).collect()];
        let (solution, termination) = optimize(self.problem, objectives, expense, options).map_err(|error| match error {
            PlanError::Solver(microlp::Error::Infeasible) => {
                let workloads = self.slots.iter().filter(|slot| slot.least < slot.demand.copies).map(|slot| slot.demand.workload.clone()).dedup().try_into_nonempty_iter();
                workloads.map_or(error, |workloads| PlanError::Conflicts(NEVec::new(PlacementConflict::Joint(workloads.collect()))))
            }
            error => error,
        })?;
        let placed = self.slots.iter().filter_map(|slot| {
            let copies = solution.var_value(slot.count).round().to_u32().filter(|copies| (1..=slot.most).contains(copies))?;
            Some((&slot.demand.workload, (slot.demand, [(slot.machine.clone(), usize::try_from(copies).ok()?)])))
        });
        let placed = placed.chunk_by(|(workload, _)| *workload);
        let demands = placed.into_iter().filter_map(|(_, slots)| {
            let (demands, hosts): (Vec<_>, Vec<_>) = slots.map(|(_, slot)| slot).unzip();
            Some(demands.first().copied()?.clone().assigned(hosts.into_iter().flatten()))
        });
        Ok((demands.collect(), termination))
    }

    fn connect(&mut self) {
        let Self { model, problem, slots } = self;
        let placed = grouped::<_, _, Vec<_>>(slots.iter().map(|slot| (&slot.demand.workload, [slot])));
        for (edge, targets) in model.workloads.prerequisites.iter().filter_map(|edge| Some((edge, placed.get(&edge.target)?))) {
            let reached = |source| targets.iter().filter(|slot| model.reachable(source, slot.machine, edge.private)).map(|slot| slot.present).collect_vec();
            placed.get(&edge.workload).into_iter().flatten().for_each(|slot| implies(problem, slot.present, reached(slot.machine)));
            model.workloads.held.get(&edge.workload).into_iter().flat_map(Demand::hosts).for_each(|(source, _)| {
                problem.add_constraint(reached(source).into_iter().map(|target| (target, 1.0)), ComparisonOp::Ge, 1.0);
            });
        }
    }

    fn occupy(&mut self) -> Vec<(Variable, f64)> {
        let Self { model, problem, slots } = self;
        let evidence = model.evidence;
        let hosts = grouped::<_, _, Vec<_>>(slots.iter().map(|slot| (slot.machine, [slot])));
        let hosts = hosts.into_iter().filter_map(|(machine, held)| Some((machine, evidence.machines.get(machine.name())?, held))).collect_vec();
        let rates = relative_rates(hosts.iter().map(|(machine, limits, _)| (machine.name(), *limits)));
        let mut occupied = BTreeMap::new();
        for (machine, limits, held) in &hosts {
            let used = problem.add_binary_var(0.0);
            occupied.insert(machine.name(), used);
            held.iter().for_each(|slot| implies(problem, slot.present, [used]));
            for (resource, available) in Resource::VARIANTS.iter().filter_map(|&resource| Some((resource, model.available(machine, limits, resource)?))) {
                capacity(problem, held.iter().map(|slot| (slot.count, slot.demand.compute.amount(resource))), available);
            }
            let ports = grouped::<_, _, Vec<_>>(held.iter().filter_map(|slot| Some((slot.demand.port?, [(slot.present, 1.0)]))));
            ports.into_values().filter(|publishing| publishing.len() > 1).for_each(|publishing| _ = problem.add_constraint(publishing, ComparisonOp::Le, 1.0));
        }
        for quota in &evidence.quotas {
            let charged = quota.by_machine.iter().filter(|(machine, _)| !evidence.allocating.contains(*machine));
            let remaining = u128::from(quota.remaining).saturating_sub(quota.required(evidence, []));
            capacity(problem, charged.filter_map(|(machine, &charge)| Some((*occupied.get(machine)?, charge))), remaining);
        }
        let vacant = hosts.iter().filter(|(machine, ..)| model.neighbors(machine).next().is_none()).map(|(machine, ..)| machine.name());
        vacant.filter_map(|machine| Some((*occupied.get(machine)?, *rates.get(machine)?))).collect()
    }

    fn retention(&mut self) -> Vec<(Variable, f64)> {
        let Self { model, problem, slots } = self;
        let running = slots.iter().filter_map(|slot| Some((slot, *model.evidence.running.get(&slot.demand.workload)?.get(slot.machine.name())?)));
        let kept = running.map(|(slot, copies)| {
            let kept = problem.add_integer_var(0.0, (0.0, f64::from(bounded(copies).min(slot.most))));
            implies(problem, kept, [slot.count]);
            (kept, -1.0)
        });
        kept.collect()
    }

    fn separation(&mut self) -> Vec<(Variable, f64)> {
        let Self { model, problem, slots } = self;
        let domains = slots.iter().filter_map(|slot| {
            let domain = model.evidence.machines.get(slot.machine.name())?.failure_domain.as_ref()?;
            Some(((&slot.demand.workload, domain), [slot.present]))
        });
        let used = grouped::<_, _, Vec<_>>(domains).into_values().map(|present| {
            let used = problem.add_binary_var(0.0);
            implies(problem, used, present);
            (used, -1.0)
        });
        used.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn bounded(copies: usize) -> u32 { u32::try_from(copies).unwrap_or(u32::MAX) }

fn implies(problem: &mut Problem, held: Variable, any: impl IntoIterator<Item = Variable>) {
    problem.add_constraint(iter::once((held, 1.0)).chain(any.into_iter().map(|variable| (variable, -1.0))), ComparisonOp::Le, 0.0);
}

fn relative_rates<'evidence>(hosts: impl Iterator<Item = (&'evidence Name, &'evidence Limits)>) -> BTreeMap<&'evidence Name, f64> {
    let rates = hosts.map(|(machine, limits)| Some((machine, limits.cost.as_ref()?))).collect::<Option<BTreeMap<_, _>>>().unwrap_or_default();
    let comparable = rates.values().map(|rate| rate.currency.to_ascii_uppercase()).all_equal() && rates.values().all(|rate| rate.per_second >= Decimal::ZERO);
    let highest = rates.values().map(|rate| rate.per_second).max().filter(|_| comparable);
    rates.into_iter().filter_map(|(machine, rate)| Some((machine, rate.per_second.checked_div(highest?)?.to_f64().filter(|rate| *rate > 0.0)?))).collect()
}

fn capacity(problem: &mut Problem, terms: impl Iterator<Item = (Variable, u64)> + Clone, limit: u128) {
    const PRECISION: u64 = 1_000_000;
    let limit = u64::try_from(limit).unwrap_or(u64::MAX);
    let terms = terms.filter_map(|(variable, weight)| Some((variable, NonZero::new(weight)?)));
    let Some(shared) = terms.clone().map(|(_, weight)| weight).reduce(gcd) else { return };
    let scale = NonZero::new((limit / shared).div_ceil(PRECISION)).unwrap_or(NonZero::<u64>::MIN);
    let units = |units: u64| u32::try_from(units).unwrap_or(u32::MAX);
    let bound = units(limit / shared / scale);
    let weighed = terms.map(|(variable, weight)| (variable, f64::from(units((weight.get() / shared).div_ceil(scale.get())).min(bound + 1))));
    problem.add_constraint(weighed, ComparisonOp::Le, f64::from(bound));
}

fn gcd(left: NonZero<u64>, right: NonZero<u64>) -> NonZero<u64> { NonZero::new(left.get() % right).map_or(right, |rest| gcd(right, rest)) }

fn optimize(mut problem: Problem, integral: [Vec<(Variable, f64)>; 3], expense: Vec<(Variable, f64)>, budget: &mut SolveOptions) -> Result<(Solution, Option<TerminationReason>), PlanError> {
    let mut options = budget.clone();
    let mut objectives = integral.into_iter().map(|terms| (terms, true)).chain([(expense, false)]).filter(|(terms, _)| !terms.is_empty()).peekable();
    let mut best = None;
    loop {
        let objective = objectives.next();
        options.time_limit = budget.time_limit;
        options.node_limit = budget.node_limit;
        let mut tier = problem.clone();
        let goal = objective.as_ref().map(|(terms, integer)| {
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
                objective.into_iter().for_each(|(terms, integer)| {
                    let bound = if integer { solution.objective().round() } else { solution.objective() + options.tolerances.feasibility };
                    problem.add_constraint(terms, ComparisonOp::Le, bound);
                });
                options.warm_start = Some(solution.iter().filter(|(variable, _)| Some(*variable) != goal).collect());
                best = Some(solution);
            }
        }
    }
}
