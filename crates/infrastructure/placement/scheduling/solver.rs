use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::{ComparisonOp, OptimizationDirection, Problem, SolveOptions, SolveOutcome, TerminationReason, VarDomain};
use nonempty_collections::NEVec;
use rust_decimal::prelude::ToPrimitive;
use strum::VariantArray;
use zirbana::errors::grouped;
use zirbana::reference::{Address, Id, Kind};

use super::choice::Goal;
use super::evidence::{Resource, incomparable};
use super::model::{Eligible, Model};
use super::workloads::{Demand, Workloads};
use crate::PlanError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Column(usize);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Term {
    variable: Column,
    weight: i128,
    most: u32,
}

struct Slot<'model> {
    demand: &'model Demand,
    machine: &'model Id<{ Kind::Machine }>,
    count: Column,
    present: Column,
    most: u32,
}

impl<'model> Slot<'model> {
    fn new(rows: &mut Rows, demand: &'model Demand, machine: &'model Id<{ Kind::Machine }>, least: usize, most: u32) -> Self {
        let count = rows.whole(bounded(least), most);
        let present = match most {
            1 => count,
            _ => {
                let present = rows.whole(0, 1);
                rows.add([(count, 1.0), (present, -f64::from(most))], ComparisonOp::Le, 0.0);
                rows.implies(present, [count]);
                present
            }
        };
        Self { demand, machine, count, present, most }
    }

    fn copies(&self, amount: u64) -> Term { Term { variable: self.count, weight: amount.into(), most: self.most } }

    const fn presence(&self, weight: i128) -> Term { Term { variable: self.present, weight, most: 1 } }
}

#[derive(Default)]
pub(super) struct Relief {
    broken: Vec<(Column, f64)>,
    shortage: Vec<(Column, f64)>,
}

#[derive(Default)]
struct Tier {
    costs: BTreeMap<Column, f64>,
    nodes: Option<u64> = None,
}

impl Tier {
    fn new(costs: impl IntoIterator<Item = (Column, f64)>) -> Self { Self { costs: costs.into_iter().collect(), .. } }

    fn reached(&self, values: &[f64]) -> f64 { self.costs.iter().filter_map(|(&Column(index), cost)| Some(cost * values.get(index)?.round())).sum() }

    fn improve(&self, rows: &Rows, best: Option<(Vec<f64>, Option<TerminationReason>)>, budget: &mut SolveOptions) -> Result<(Vec<f64>, Option<TerminationReason>), PlanError> {
        let mut problem = Problem::new(OptimizationDirection::Minimize);
        let variables = rows.columns.iter().enumerate().map(|(index, &(domain, range))| {
            let cost = self.costs.get(&Column(index)).copied().unwrap_or_default();
            if domain == VarDomain::Real { problem.add_var(cost, range) } else { problem.add_integer_var(cost, range) }
        });
        let variables = variables.collect_vec();
        rows.limits
            .iter()
            .for_each(|(terms, comparison, bound)| _ = problem.add_constraint(terms.iter().filter_map(|&(Column(index), weight)| Some((*variables.get(index)?, weight))), *comparison, *bound));
        let (mut options, exact) = (budget.clone(), SolveOptions::default());
        options.int_tol = options.int_tol.min(exact.int_tol);
        options.tolerances.feasibility = options.tolerances.feasibility.min(exact.tolerances.feasibility);
        options.node_limit = iter::chain(budget.node_limit, self.nodes).min();
        options.warm_start = best.as_ref().map(|(values, _)| iter::zip(variables.iter().copied(), values.iter().copied()).collect());
        let outcome = problem.solve_with(options)?;
        let (stats, reason) = (outcome.stats(), outcome.termination_reason());
        budget.time_limit = budget.time_limit.map(|remaining| remaining.saturating_sub(stats.elapsed));
        budget.node_limit = budget.node_limit.map(|remaining| remaining.saturating_sub(stats.nodes_solved));
        let stopped = (reason != TerminationReason::ProvenOptimal).then_some(reason);
        match (outcome, best) {
            (SolveOutcome::Solution(solution), best) => Ok((variables.iter().map(|&variable| solution.var_value(variable)).collect(), best.and_then(|(_, earlier)| earlier).or(stopped))),
            (SolveOutcome::Interrupted(_), Some((values, earlier))) => Ok((values, earlier.or(stopped))),
            (SolveOutcome::Interrupted(_), None) => Err(PlanError::Interrupted { reason, stats }),
        }
    }
}

struct Rows {
    columns: Vec<(VarDomain, (f64, f64))>,
    limits: Vec<(Vec<(Column, f64)>, ComparisonOp, f64)>,
    relief: Option<Relief>,
    exact: i128,
}

impl Rows {
    fn new(relief: Option<Relief>) -> Self {
        let SolveOptions { int_tol, tolerances, .. } = SolveOptions::default();
        let exact = ((1.0 - tolerances.feasibility) / int_tol).to_i128().unwrap_or_default();
        Self { columns: Vec::new(), limits: Vec::new(), relief, exact }
    }

    fn column(&mut self, domain: VarDomain, range: (f64, f64)) -> Column {
        self.columns.push((domain, range));
        Column(self.columns.len() - 1)
    }

    fn whole(&mut self, least: u32, most: u32) -> Column { self.column(VarDomain::Integer, (least.into(), most.into())) }

    fn add(&mut self, terms: impl IntoIterator<Item = (Column, f64)>, comparison: ComparisonOp, bound: f64) { self.limits.push((terms.into_iter().collect(), comparison, bound)); }

    fn implies(&mut self, held: Column, any: impl IntoIterator<Item = Column>) { self.add(iter::once((held, 1.0)).chain(any.into_iter().map(|column| (column, -1.0))), ComparisonOp::Le, 0.0); }

    fn join(&mut self, terms: &[Term], bound: i128) {
        let excess = peak(terms) - bound;
        let relief = self.relief.as_ref().map_or(0, |_| excess);
        match excess {
            ..=0 => (),
            _ if terms.iter().map(|term| term.weight.abs()).sum::<i128>() + relief <= self.exact => self.limit(terms, bound, excess),
            _ => self.split(terms, bound),
        }
    }

    fn limit(&mut self, terms: &[Term], bound: i128, excess: i128) {
        let relieved = self.relief.is_some().then(|| {
            let (broken, shortage) = (self.whole(0, 1), self.column(VarDomain::Real, (0.0, 1.0)));
            self.implies(shortage, [broken]);
            self.relief.iter_mut().for_each(|relief| {
                relief.broken.push((broken, 1.0));
                relief.shortage.push((shortage, 1.0));
            });
            (shortage, -number(excess))
        });
        self.add(weighed(terms).chain(relieved), ComparisonOp::Le, number(bound));
    }

    fn split(&mut self, terms: &[Term], bound: i128) {
        let digits = match terms.iter().fold(0_i128, |bits, term| bits | term.weight).trailing_zeros() {
            0 => (self.exact / (terms.len() as i128 + 1)).max(2).ilog2(),
            shared => shared,
        };
        let unit = 1_i128 << digits;
        let low = terms.iter().map(|term| Term { weight: term.weight & (unit - 1), ..*term }).collect_vec();
        let (room, high) = (bound & (unit - 1), terms.iter().map(|term| Term { weight: term.weight >> digits, ..*term }));
        let carried = (peak(&low) > room).then(|| {
            let most = bounded(((peak(&low) - room - 1) >> digits) + 1);
            let carry = Term { variable: self.whole(0, most), weight: 1, most };
            self.add(weighed(&low).chain([(carry.variable, -number(unit))]), ComparisonOp::Le, number(room));
            carry
        });
        self.join(&high.filter(|term| term.weight != 0).chain(carried).collect_vec(), bound >> digits);
    }

    fn occupy<'model>(&mut self, model: &Model<'model>, slots: &[Slot<'model>]) -> BTreeMap<&'model Id<{ Kind::Machine }>, Column> {
        let hosts = grouped::<_, _, Vec<_>>(slots.iter().map(|slot| (slot.machine, [slot])));
        let used = hosts.into_iter().map(|(machine, held)| {
            let used = self.whole(0, 1);
            held.iter().for_each(|slot| self.implies(slot.present, [used]));
            let limits = model.evidence.machines.get(machine.name());
            for (resource, available) in Resource::VARIANTS.iter().filter_map(|&resource| Some((resource, i128::from(model.available(machine, limits?, resource)?)))) {
                let terms = held.iter().map(|slot| slot.copies(slot.demand.compute.amount(resource))).collect_vec();
                let room = (peak(&terms) > available).then_some(Term { variable: used, weight: -available, most: 1 });
                room.into_iter().for_each(|room| self.join(&terms.iter().copied().chain([room]).collect_vec(), 0));
            }
            let ports = grouped::<_, _, Vec<_>>(held.iter().flat_map(|slot| slot.demand.ports.iter().map(move |&port| (port, [slot.presence(1)]))));
            ports.into_values().for_each(|publishing| self.join(&publishing, 1));
            (machine, used)
        });
        let used = used.collect::<BTreeMap<_, _>>();
        for quota in model.quotas() {
            let charged = |machine: Option<&'model Id<{ Kind::Machine }>>| i128::try_from(quota.required(model.evidence, machine.map(Id::name))).unwrap_or(i128::MAX);
            let terms = used.iter().map(|(&machine, &variable)| Term { variable, weight: charged(Some(machine)) - charged(None), most: 1 });
            self.join(&terms.collect_vec(), i128::from(quota.remaining) - charged(None));
        }
        used
    }

    fn connect<'model>(&mut self, model: &Model<'model>, slots: &[Slot<'model>]) {
        let Workloads { requested, held, prerequisites } = model.workloads;
        let placed = slots.iter().map(|slot| ((&slot.demand.workload, slot.machine), slot)).collect::<BTreeMap<_, _>>();
        let at = |workload: &'model Address, machine: &'model Id<{ Kind::Machine }>| placed.get(&(workload, machine)).copied();
        let needs = prerequisites.iter().filter(|edge| requested.contains_key(&edge.target)).flat_map(|edge| {
            let bound = -i128::from(held.contains_key(&edge.workload));
            model.reaches(edge).map(move |(source, reached)| {
                let serving = reached.into_iter().filter_map(|target| at(&edge.target, target)).map(|slot| slot.presence(-1));
                (at(&edge.workload, source).map(|slot| slot.presence(1)).into_iter().chain(serving).collect_vec(), bound)
            })
        });
        needs.collect::<BTreeSet<_>>().into_iter().for_each(|(terms, bound)| self.join(&terms, bound));
    }

    fn preferred(&mut self, goal: Goal, model: &Model<'_>, slots: &[Slot<'_>]) -> Vec<(Column, f64)> {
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
                let used = grouped::<_, _, Vec<_>>(domains).into_values().map(|present| {
                    let used = self.whole(0, 1);
                    self.implies(used, present);
                    (used, -1.0)
                });
                used.collect()
            }
            Goal::Machines => several.map(|slot| (slot.present, -1.0)).collect(),
        }
    }

    fn tiers<'model>(&mut self, model: &Model<'model>, slots: &[Slot<'model>], used: &BTreeMap<&'model Id<{ Kind::Machine }>, Column>) -> Vec<Tier> {
        Goal::VARIANTS.iter().map(|&goal| self.preferred(goal, model, slots)).chain([expense(model, used)]).filter(|costs| !costs.is_empty()).map(Tier::new).collect()
    }
}

#[derive(Clone, Copy)]
pub(super) enum Search {
    Fitting,
    Best,
    Nearest,
}

pub(super) struct Program<'model> {
    rows: Rows,
    slots: Vec<Slot<'model>>,
    tiers: Vec<Tier>,
}

impl<'model> Program<'model> {
    pub(super) fn new(model: Model<'model>, choices: &[Eligible<'model>], search: Search) -> Self {
        let mut rows = Rows::new(matches!(search, Search::Nearest).then(Relief::default));
        let slots = choices.iter().flat_map(|choice| {
            let slots = choice.active.iter().map(|(&machine, copies)| Slot::new(&mut rows, choice.demand, machine, choice.least(machine, copies), bounded(*copies.end()))).collect_vec();
            rows.add(slots.iter().map(|slot| (slot.count, 1.0)), ComparisonOp::Eq, f64::from(bounded(choice.demand.copies)));
            slots
        });
        let slots = slots.collect_vec();
        rows.connect(&model, &slots);
        let used = rows.occupy(&model, &slots);
        let tiers = match (search, rows.relief.take()) {
            (Search::Fitting, _) => Vec::new(),
            (Search::Best, _) => rows.tiers(&model, &slots, &used),
            (Search::Nearest, relief) => {
                let Relief { broken, shortage } = relief.unwrap_or_default();
                let nodes = u64::try_from(slots.len().saturating_mul(broken.len())).ok();
                rows.add(broken.iter().copied(), ComparisonOp::Ge, 1.0);
                vec![Tier::new(broken), Tier { nodes, ..Tier::new(shortage) }]
            }
        };
        Self { rows, slots, tiers }
    }

    pub(super) fn solve(self, budget: &mut SolveOptions) -> Result<(Vec<(&'model Demand, &'model Id<{ Kind::Machine }>, usize)>, Option<TerminationReason>), PlanError> {
        let Self { mut rows, slots, tiers } = self;
        let tiers = NEVec::try_from_vec(tiers).unwrap_or_else(|| NEVec::new(Tier::default()));
        let (first, rest) = tiers.split_first();
        let found = first.improve(&rows, None, budget)?;
        let (values, termination) = rest.iter().zip(tiers.iter()).try_fold(found, |found, (tier, settled)| {
            rows.add(settled.costs.iter().map(|(&column, &cost)| (column, cost)), ComparisonOp::Le, settled.reached(&found.0));
            tier.improve(&rows, Some(found), budget)
        })?;
        let placed = slots.iter().filter_map(|slot| Some((slot.demand, slot.machine, values.get(slot.count.0)?.round().to_usize().filter(|copies| *copies > 0)?)));
        Ok((placed.collect(), termination))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn bounded(copies: impl TryInto<u32>) -> u32 { copies.try_into().unwrap_or(u32::MAX) }

fn number(units: i128) -> f64 { units.to_f64().unwrap_or(f64::INFINITY) }

fn peak(terms: &[Term]) -> i128 { terms.iter().map(|term| term.weight.max(0) * i128::from(term.most)).sum() }

fn weighed(terms: &[Term]) -> impl Iterator<Item = (Column, f64)> { terms.iter().filter(|term| term.weight != 0).map(|term| (term.variable, number(term.weight))) }

fn expense<'model>(model: &Model<'model>, used: &BTreeMap<&'model Id<{ Kind::Machine }>, Column>) -> Vec<(Column, f64)> {
    let vacant = used.iter().filter(|(machine, _)| model.neighbors(machine).next().is_none());
    let prices = vacant.filter_map(|(&machine, &column)| Some(((machine, column), model.evidence.machines.get(machine.name())?.cost.as_ref()))).collect::<BTreeMap<_, _>>();
    let charged = prices.iter().filter(|_| incomparable(&prices).is_none()).filter_map(|(&(_, column), &price)| Some((column, price?.per_second))).filter(|(_, rate)| !rate.is_zero()).collect_vec();
    let lowest = charged.iter().map(|(_, rate)| *rate).min();
    charged.into_iter().filter_map(|(column, rate)| Some((column, rate.checked_div(lowest?)?.to_f64()?))).collect()
}
