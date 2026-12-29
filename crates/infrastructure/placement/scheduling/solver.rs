use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::{SolveOptions, TerminationReason};
use rust_decimal::prelude::ToPrimitive;
use strum::VariantArray;
use zirbana::errors::grouped;
use zirbana::reference::{Address, Id, Kind};

use super::model::{Eligible, Model};
use super::program::{Hardness, Objective, Program, Variable};
use super::workloads::{Demand, Workloads};
use super::{alternatives::Goal, inventory::incomparable};
use crate::PlanError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Search {
    Feasible,
    Optimal,
    Relaxed,
}

struct Assignment<'model> {
    demand: &'model Demand,
    machine: &'model Id<{ Kind::Machine }>,
    copies: Variable,
    is_placed: Variable,
    most: u32,
}

struct Formulation<'model> {
    model: Model<'model>,
    program: Program,
    assignments: Vec<Assignment<'model>>,
    opened: BTreeMap<&'model Id<{ Kind::Machine }>, Variable>,
}

impl<'model> Formulation<'model> {
    fn new(model: Model<'model>, choices: &[Eligible<'model>], hardness: Hardness) -> Self {
        let mut program = Program::new(hardness);
        let assignments = choices.iter().flat_map(|choice| {
            let assignments = choice.bounds().map(|(machine, range)| {
                let most = bounded(*range.end());
                let copies = program.count(bounded(*range.start()), most);
                Assignment { demand: choice.demand, machine, copies, is_placed: program.indicate(copies, most), most }
            });
            let assignments = assignments.collect_vec();
            program.equals(assignments.iter().map(|assignment| assignment.copies), choice.demand.copies as i128);
            assignments
        });
        let assignments = assignments.collect_vec();
        let mut formulation = Self { model, program, assignments, opened: BTreeMap::new() };
        formulation.reach_prerequisites();
        formulation.opened = formulation.fit_machines();
        formulation.stay_within_quotas();
        formulation
    }

    // --- [CONSTRAINTS]

    fn reach_prerequisites(&mut self) {
        let (model, program, assignments) = (&self.model, &mut self.program, &self.assignments);
        let Workloads { requested, current, prerequisites, .. } = model.workloads;
        let placed = assignments.iter().map(|assignment| ((&assignment.demand.workload, assignment.machine), assignment.is_placed)).collect::<BTreeMap<_, _>>();
        let at = |workload: &'model Address, machine: &'model Id<{ Kind::Machine }>, weight: i128| Some((*placed.get(&(workload, machine))?, weight));
        let reached = prerequisites.iter().filter(|edge| requested.contains_key(&edge.target)).flat_map(|edge| {
            let bound = -i128::from(current.contains_key(&edge.workload));
            model.candidates(&edge.workload).map(move |source| {
                let serving = model.reached(edge, source).filter_map(|target| at(&edge.target, target, -1));
                (at(&edge.workload, source, 1).into_iter().chain(serving).collect_vec(), bound)
            })
        });
        reached.collect::<BTreeSet<_>>().into_iter().for_each(|(terms, bound)| program.at_most(&terms, bound));
    }

    fn fit_machines(&mut self) -> BTreeMap<&'model Id<{ Kind::Machine }>, Variable> {
        let (model, program, assignments) = (&self.model, &mut self.program, &self.assignments);
        let machines = grouped::<_, _, Vec<_>>(assignments.iter().map(|assignment| (assignment.machine, [assignment])));
        let opened = machines.into_iter().map(|(machine, here)| {
            let is_opened = program.choice();
            here.iter().for_each(|assignment| program.implies(assignment.is_placed, [is_opened]));
            for (limits, resource, room, needs_proxy) in model.room(machine) {
                let proxied = here.iter().filter(|assignment| needs_proxy && assignment.demand.proxy_bytes > 0);
                let proxy = proxied.clone().next().map(|first| {
                    let is_running = program.choice();
                    proxied.for_each(|assignment| program.implies(assignment.is_placed, [is_running]));
                    (is_running, i128::from(first.demand.proxy_bytes))
                });
                let added = here.iter().filter(|assignment| assignment.demand.active(machine, resource) == 0);
                let needed = added.map(|assignment| (assignment.copies, i128::from(assignment.demand.amount(machine, limits, resource)))).chain(proxy).collect_vec();
                let capacity = i128::from(room.unwrap_or_default());
                let provided = (program.largest(&needed) > capacity).then_some((is_opened, -capacity));
                provided.into_iter().for_each(|provided| program.at_most(&needed.iter().copied().chain([provided]).collect_vec(), 0));
            }
            let ports = here.iter().flat_map(|assignment| assignment.demand.ports.iter().map(move |&port| (port, [(assignment.is_placed, 1)])));
            grouped::<_, _, Vec<_>>(ports).into_values().for_each(|publishing| program.at_most(&publishing, 1));
            (machine, is_opened)
        });
        opened.collect()
    }

    fn stay_within_quotas(&mut self) {
        let (model, program, opened) = (&self.model, &mut self.program, &self.opened);
        let units = |count| i128::try_from(count).unwrap_or(i128::MAX);
        for quota in &model.evidence.quotas {
            let ordered = quota.required(model.evidence, []);
            let terms = opened.iter().map(|(&machine, &is_opened)| {
                let order = quota.orders.get(&Address::from(machine)).filter(|_| !model.evidence.allocating.contains(machine.name())).copied().unwrap_or_default();
                (is_opened, units(ordered + u128::from(order)) - units(ordered))
            });
            program.at_most(&terms.collect_vec(), i128::from(quota.remaining) - units(ordered));
        }
    }

    // --- [OBJECTIVES]

    fn rewarded(&mut self, goal: Goal) -> Objective {
        let (model, program, assignments) = (&self.model, &mut self.program, &self.assignments);
        let evidence = model.evidence;
        let replicated = assignments.iter().filter(|assignment| assignment.demand.copies > 1);
        let rewarded: Vec<_> = match goal {
            Goal::Running => {
                let running = assignments.iter().filter_map(|assignment| Some((assignment, bounded(*evidence.running.get(&assignment.demand.workload)?.get(assignment.machine.name())?))));
                let kept = running.map(|(assignment, copies)| match copies {
                    copies if copies < assignment.most => {
                        let kept = program.count(0, copies);
                        program.implies(kept, [assignment.copies]);
                        kept
                    }
                    _ => assignment.copies,
                });
                kept.collect()
            }
            Goal::Domains => {
                let domains = replicated.filter_map(|assignment| {
                    let domain = evidence.machines.get(assignment.machine.name())?.failure_domain.as_ref()?;
                    Some(((&assignment.demand.workload, domain), [assignment.is_placed]))
                });
                let covered = grouped::<_, _, Vec<_>>(domains).into_values().map(|placed| {
                    let is_covered = program.choice();
                    program.implies(is_covered, placed);
                    is_covered
                });
                covered.collect()
            }
            Goal::Machines => replicated.map(|assignment| assignment.is_placed).collect(),
        };
        Objective { weights: rewarded.into_iter().map(|variable| (variable, -1.0)).collect(), .. }
    }

    fn cost(&self) -> Objective {
        let prices = self.model.prices(self.opened.keys().copied());
        let is_comparable = incomparable(&prices).is_none();
        let rates = self.opened.iter().filter(|_| is_comparable).filter_map(|(machine, &is_opened)| Some((is_opened, (*prices.get(machine)?)?.per_second)));
        let rates = rates.filter(|(_, rate)| !rate.is_zero()).collect_vec();
        let lowest = rates.iter().map(|(_, rate)| *rate).min().and_then(|rate| rate.to_f64());
        let weights = rates.into_iter().map(|(is_opened, rate)| Some((is_opened, rate.to_f64()? / lowest?))).collect::<Option<_>>();
        Objective { weights: weights.unwrap_or_default(), .. }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn assign<'model>(
    model: &Model<'model>,
    choices: &[Eligible<'model>],
    search: Search,
    budget: &mut SolveOptions,
) -> Result<(Vec<(&'model Demand, &'model Id<{ Kind::Machine }>, usize)>, Option<TerminationReason>), PlanError> {
    let hardness = if search == Search::Relaxed { Hardness::Soft } else { Hardness::Hard };
    let mut formulation = Formulation::new(*model, choices, hardness);
    let objectives = match search {
        Search::Feasible | Search::Relaxed => Vec::new(),
        Search::Optimal =>
            Goal::VARIANTS.iter().map(|&goal| formulation.rewarded(goal)).collect_vec().into_iter().chain([formulation.cost()]).filter(|objective| !objective.weights.is_empty()).collect(),
    };
    let Formulation { program, assignments, .. } = formulation;
    let solution = match search {
        Search::Feasible | Search::Optimal => program.solve(objectives, budget),
        Search::Relaxed => program.relieve(assignments.len(), budget),
    }?;
    let placed = assignments.into_iter().map(|Assignment { demand, machine, copies, .. }| (demand, machine, solution.count(copies))).filter(|(.., copies)| *copies > 0);
    Ok((placed.collect(), solution.termination))
}

fn bounded(copies: usize) -> u32 { copies.try_into().unwrap_or(u32::MAX) }
