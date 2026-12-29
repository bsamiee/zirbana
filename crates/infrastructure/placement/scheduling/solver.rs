use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::{ComparisonOp, OptimizationDirection, Problem, SolveOptions, SolveOutcome, TerminationReason, VarDomain};
use rust_decimal::prelude::ToPrimitive;
use strum::VariantArray;
use tokio::time::Instant;
use zirbana::errors::grouped;
use zirbana::reference::{Address, Id, Kind};

use super::model::{Eligible, Model};
use super::workloads::{Demand, Workloads};
use super::{alternatives::Goal, inventory::incomparable};
use crate::PlanError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Search {
    Fitting,
    Best,
    Nearest,
}

struct Slot<'model> {
    demand: &'model Demand,
    machine: &'model Id<{ Kind::Machine }>,
    count: usize,
    present: usize,
    most: u32,
}

#[derive(Default)]
struct Tier {
    nodes: Option<u64> = None,
    costs: BTreeMap<usize, f64>,
}

struct Program {
    search: Search,
    exact: i128,
    columns: Vec<(VarDomain, u32, u32)> = Vec::new(),
    rows: Vec<(Vec<(usize, f64)>, ComparisonOp, f64)> = Vec::new(),
    shortages: Vec<(usize, usize)> = Vec::new(),
}

impl Program {
    fn column(&mut self, domain: VarDomain, least: u32, most: u32) -> usize {
        self.columns.push((domain, least, most));
        self.columns.len() - 1
    }

    fn whole(&mut self, least: u32, most: u32) -> usize { self.column(VarDomain::Integer, least, most) }

    fn add(&mut self, terms: impl IntoIterator<Item = (usize, i128)>, comparison: ComparisonOp, bound: i128) {
        let number = |units: i128| units.to_f64().unwrap_or(f64::INFINITY);
        self.rows.push((terms.into_iter().filter(|(_, weight)| *weight != 0).map(|(column, weight)| (column, number(weight))).collect(), comparison, number(bound)));
    }

    fn implies(&mut self, held: usize, any: impl IntoIterator<Item = usize>) { self.add(iter::once((held, 1)).chain(any.into_iter().map(|column| (column, -1))), ComparisonOp::Le, 0); }

    fn shortage(&mut self) -> usize {
        let (broken, short) = (self.whole(0, 1), self.column(VarDomain::Real, 0, 1));
        self.implies(short, [broken]);
        self.shortages.push((broken, short));
        short
    }

    fn peak(&self, terms: &[(usize, i128)]) -> i128 { terms.iter().filter_map(|&(column, weight)| Some(weight.max(0) * i128::from(self.columns.get(column)?.2))).sum() }

    fn limit(&mut self, terms: &[(usize, i128)], bound: i128) {
        let excess = self.peak(terms) - bound;
        let relief = i128::from(self.search == Search::Nearest) * excess;
        match excess {
            ..=0 => (),
            _ if terms.iter().map(|(_, weight)| weight.abs()).sum::<i128>() + relief <= self.exact => {
                let relieved = (relief > 0).then(|| (self.shortage(), -relief));
                self.add(terms.iter().copied().chain(relieved), ComparisonOp::Le, bound);
            }
            _ => self.split(terms, bound),
        }
    }

    fn split(&mut self, terms: &[(usize, i128)], bound: i128) {
        let digits = match terms.iter().fold(0_i128, |bits, (_, weight)| bits | weight).trailing_zeros() {
            0 => (self.exact / (terms.len() as i128 + 1)).max(2).ilog2(),
            shared => shared,
        };
        let unit = 1_i128 << digits;
        let low = terms.iter().map(|&(column, weight)| (column, weight & (unit - 1))).collect_vec();
        let room = bound & (unit - 1);
        let over = self.peak(&low) - room;
        let carried = (over > 0).then(|| {
            let carry = self.whole(0, bounded(((over - 1) >> digits) + 1));
            self.add(low.into_iter().chain([(carry, -unit)]), ComparisonOp::Le, room);
            (carry, 1)
        });
        let high = terms.iter().map(|&(column, weight)| (column, weight >> digits)).filter(|(_, weight)| *weight != 0);
        self.limit(&high.chain(carried).collect_vec(), bound >> digits);
    }

    fn place<'model>(&mut self, choice: &Eligible<'model>) -> Vec<Slot<'model>> {
        let slots = choice.bounds().map(|(machine, copies)| {
            let most = bounded(*copies.end());
            let count = self.whole(bounded(*copies.start()), most);
            let present = match most {
                1 => count,
                _ => {
                    let present = self.whole(0, 1);
                    self.add([(count, 1), (present, -i128::from(most))], ComparisonOp::Le, 0);
                    self.implies(present, [count]);
                    present
                }
            };
            Slot { demand: choice.demand, machine, count, present, most }
        });
        let slots = slots.collect_vec();
        self.add(slots.iter().map(|slot| (slot.count, 1)), ComparisonOp::Eq, choice.demand.copies as i128);
        slots
    }

    fn connect<'model>(&mut self, model: &Model<'model>, slots: &[Slot<'model>]) {
        let Workloads { requested, held, prerequisites, .. } = model.workloads;
        let placed = slots.iter().map(|slot| ((&slot.demand.workload, slot.machine), slot.present)).collect::<BTreeMap<_, _>>();
        let at = |workload: &'model Address, machine: &'model Id<{ Kind::Machine }>, weight: i128| Some((*placed.get(&(workload, machine))?, weight));
        let needs = prerequisites.iter().filter(|edge| requested.contains_key(&edge.target)).flat_map(|edge| {
            let bound = -i128::from(held.contains_key(&edge.workload));
            model.candidates(&edge.workload).map(move |source| {
                let serving = model.reached(edge, source).filter_map(|target| at(&edge.target, target, -1));
                (at(&edge.workload, source, 1).into_iter().chain(serving).collect_vec(), bound)
            })
        });
        needs.collect::<BTreeSet<_>>().into_iter().for_each(|(terms, bound)| self.limit(&terms, bound));
    }

    fn occupy<'model>(&mut self, model: &Model<'model>, slots: &[Slot<'model>]) -> BTreeMap<&'model Id<{ Kind::Machine }>, usize> {
        let hosts = grouped::<_, _, Vec<_>>(slots.iter().map(|slot| (slot.machine, [slot])));
        let used = hosts.into_iter().map(|(machine, held)| {
            let used = self.whole(0, 1);
            held.iter().for_each(|slot| self.implies(slot.present, [used]));
            for (limits, resource, room, proxy) in model.room(machine) {
                let shared = held.iter().filter(|slot| proxy && slot.demand.proxy_bytes > 0);
                let front = shared.clone().next().map(|first| {
                    let active = self.whole(0, 1);
                    shared.for_each(|slot| self.implies(slot.present, [active]));
                    (active, i128::from(first.demand.proxy_bytes))
                });
                let extra = held.iter().filter(|slot| slot.demand.active(machine, resource) == 0);
                let needed = extra.map(|slot| (slot.count, i128::from(slot.demand.amount(machine, limits, resource)))).chain(front).collect_vec();
                let room = room.unwrap_or_default();
                let opened = (self.peak(&needed) > i128::from(room)).then(|| (used, -i128::from(room)));
                opened.into_iter().for_each(|opened| self.limit(&needed.iter().copied().chain([opened]).collect_vec(), 0));
            }
            let ports = grouped::<_, _, Vec<_>>(held.iter().flat_map(|slot| slot.demand.ports.iter().map(move |&port| (port, [(slot.present, 1)]))));
            ports.into_values().for_each(|publishing| self.limit(&publishing, 1));
            (machine, used)
        });
        let used = used.collect::<BTreeMap<_, _>>();
        for quota in &model.evidence.quotas {
            let baseline = quota.required(model.evidence, []);
            let charged = |units| i128::try_from(units).unwrap_or(i128::MAX);
            let terms = used.iter().map(|(&machine, &used)| {
                let order = quota.orders.get(&Address::from(machine)).filter(|_| !model.evidence.allocating.contains(machine.name())).copied().unwrap_or_default();
                (used, charged(baseline + u128::from(order)) - charged(baseline))
            });
            self.limit(&terms.collect_vec(), i128::from(quota.remaining) - charged(baseline));
        }
        used
    }

    fn preferred(&mut self, goal: Goal, model: &Model<'_>, slots: &[Slot<'_>]) -> BTreeMap<usize, f64> {
        let several = slots.iter().filter(|slot| slot.demand.copies > 1);
        match goal {
            Goal::Running => {
                let running = slots.iter().filter_map(|slot| Some((slot, bounded(*model.evidence.running.get(&slot.demand.workload)?.get(slot.machine.name())?))));
                let kept = running.map(|(slot, copies)| match copies {
                    copies if copies < slot.most => {
                        let kept = self.whole(0, copies);
                        self.implies(kept, [slot.count]);
                        (kept, -1.0)
                    }
                    _ => (slot.count, -1.0),
                });
                kept.collect()
            }
            Goal::Domains => {
                let domains = several.filter_map(|slot| Some(((&slot.demand.workload, model.evidence.machines.get(slot.machine.name())?.failure_domain.as_ref()?), [slot.present])));
                let reached = grouped::<_, _, Vec<_>>(domains).into_values().map(|present| {
                    let reached = self.whole(0, 1);
                    self.implies(reached, present);
                    (reached, -1.0)
                });
                reached.collect()
            }
            Goal::Machines => several.map(|slot| (slot.present, -1.0)).collect(),
        }
    }

    fn improve(&mut self, Tier { costs, nodes }: Tier, best: Option<(Vec<f64>, Option<TerminationReason>)>, budget: &mut SolveOptions) -> Result<(Vec<f64>, Option<TerminationReason>), PlanError> {
        let started = Instant::now();
        let mut problem = Problem::new(OptimizationDirection::Minimize);
        let variables = self.columns.iter().enumerate().map(|(column, &(domain, least, most))| {
            let (cost, range) = (costs.get(&column).copied().unwrap_or_default(), (least.into(), most.into()));
            if domain == VarDomain::Real { problem.add_var(cost, range) } else { problem.add_integer_var(cost, range) }
        });
        let variables = variables.collect_vec();
        for (terms, comparison, bound) in &self.rows {
            problem.add_constraint(terms.iter().filter_map(|&(column, weight)| Some((*variables.get(column)?, weight))), *comparison, *bound);
        }

        let (mut options, exact) = (budget.clone(), SolveOptions::default());
        options.int_tol = options.int_tol.min(exact.int_tol);
        options.tolerances.feasibility = options.tolerances.feasibility.min(exact.tolerances.feasibility);
        options.node_limit = iter::chain(budget.node_limit, nodes).min();
        options.warm_start = best.as_ref().map(|(values, _)| iter::zip(variables, values.iter().copied()).collect());
        let outcome = problem.solve_with(options);
        budget.time_limit = budget.time_limit.map(|remaining| remaining.saturating_sub(started.elapsed()));

        let outcome = outcome?;
        let (stats, reason) = (outcome.stats(), outcome.termination_reason());
        budget.node_limit = budget.node_limit.map(|remaining| remaining.saturating_sub(stats.nodes_solved));
        let (values, earlier) = best.unzip();
        let values = match (outcome, values) {
            (SolveOutcome::Solution(solution), _) => Ok(solution.iter().map(|(_, value)| value).collect_vec()),
            (SolveOutcome::Interrupted(_), Some(values)) => Ok(values),
            (SolveOutcome::Interrupted(_), None) => Err(PlanError::Interrupted { reason, stats }),
        }?;
        let reached = costs.iter().filter_map(|(&column, cost)| Some(cost * values.get(column)?.round())).sum::<f64>();
        self.rows.push((costs.into_iter().collect(), ComparisonOp::Le, reached));
        Ok((values, earlier.flatten().or_else(|| (reason != TerminationReason::ProvenOptimal).then_some(reason))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn assign<'model>(
    model: &Model<'model>,
    choices: &[Eligible<'model>],
    search: Search,
    budget: &mut SolveOptions,
) -> Result<(Vec<(&'model Demand, &'model Id<{ Kind::Machine }>, usize)>, Option<TerminationReason>), PlanError> {
    let SolveOptions { int_tol, tolerances, .. } = SolveOptions::default();
    let mut program = Program { search, exact: ((1.0 - tolerances.feasibility) / int_tol).to_i128().unwrap_or_default(), .. };
    let slots = choices.iter().flat_map(|choice| program.place(choice)).collect_vec();
    program.connect(model, &slots);
    let used = program.occupy(model, &slots);
    let tiers: Vec<Tier> = match search {
        Search::Fitting => Vec::new(),
        Search::Best => {
            let goals = Goal::VARIANTS.iter().map(|&goal| program.preferred(goal, model, &slots)).chain([expense(model, &used)]);
            goals.filter(|costs| !costs.is_empty()).map(|costs| Tier { costs, .. }).collect()
        }
        Search::Nearest => {
            let (broken, short): (BTreeMap<_, _>, BTreeMap<_, _>) = program.shortages.iter().map(|&(broken, short)| ((broken, 1.0), (short, 1.0))).unzip();
            program.add(broken.keys().map(|&broken| (broken, 1)), ComparisonOp::Ge, 1);
            vec![Tier { costs: broken, .. }, Tier { nodes: u64::try_from(slots.len().saturating_mul(short.len())).ok(), costs: short }]
        }
    };
    let mut tiers = tiers.into_iter();
    let found = program.improve(tiers.next().unwrap_or_default(), None, budget)?;
    let (values, termination) = tiers.try_fold(found, |found, tier| program.improve(tier, Some(found), budget))?;
    let placed = slots.iter().filter_map(|slot| Some((slot.demand, slot.machine, values.get(slot.count)?.round().to_usize().filter(|copies| *copies > 0)?)));
    Ok((placed.collect(), termination))
}

fn expense<'model>(model: &Model<'model>, used: &BTreeMap<&'model Id<{ Kind::Machine }>, usize>) -> BTreeMap<usize, f64> {
    let prices = model.prices(used.keys().copied());
    let is_comparable = incomparable(&prices).is_none();
    let rates = used.iter().filter(|_| is_comparable).filter_map(|(machine, &column)| Some((column, (*prices.get(machine)?)?.per_second)));
    let rates = rates.filter(|(_, rate)| !rate.is_zero()).collect_vec();
    let lowest = rates.iter().map(|(_, rate)| *rate).min().and_then(|rate| rate.to_f64());
    rates.into_iter().map(|(column, rate)| Some((column, rate.to_f64()? / lowest?))).collect::<Option<_>>().unwrap_or_default()
}

fn bounded(copies: impl TryInto<u32>) -> u32 { copies.try_into().unwrap_or(u32::MAX) }
