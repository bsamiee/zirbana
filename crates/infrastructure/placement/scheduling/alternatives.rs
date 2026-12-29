use core::{cmp::Reverse, fmt};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use rust_decimal::Decimal;
use serde::{Serialize, Serializer};
use strum::VariantArray;
use zirbana::reference::{Address, Id, Kind};

use super::inventory::{Evidence, Price, incomparable};
use super::model::{Eligible, Model, by_machine};
use super::workloads::{Demand, Workloads};
use crate::errors::PlacementConflict;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Choice {
    pub on: BTreeMap<Id<{ Kind::Machine }>, usize>,
    pub passed: BTreeMap<Id<{ Kind::Machine }>, Passed>,
}

impl fmt::Display for Choice {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "on {}", self.on.iter().format_with(", ", |(machine, copies), line| line(&format_args!("{machine} ({copies})"))))?;
        self.passed.iter().try_for_each(|(machine, passed)| writeln!(out, "  not {machine}: {passed}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Passed {
    #[display("{_0}")]
    Refused(
        #[schemars(with = "String")]
        #[serde(serialize_with = "serialize_conflict")]
        PlacementConflict,
    ),
    #[display("it would keep {kept} of {held} {goal}")]
    Fewer { goal: Goal, held: usize, kept: usize },
    #[display("it would cost {_0} more")]
    Costs(Price),
    #[display(
        "it would serve as well, and cost did not decide because {machine} {}",
        price.as_ref().map_or_else(|| "has no known price".to_owned(), |price| format!("costs {price}, which does not compare with the other prices"))
    )]
    Incomparable { machine: Id<{ Kind::Machine }>, price: Option<Price> },
    #[display("it would serve as well")]
    Equal,
    #[display("it would serve better, and the search did not reach it")]
    Better,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, strum::VariantArray, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Goal {
    #[display("running copies")]
    Running,
    #[display("failure domains")]
    Domains,
    #[display("machines")]
    Machines,
}

impl Goal {
    fn score(self, Demand { workload, copies, machines, .. }: &Demand, evidence: &Evidence) -> usize {
        match self {
            Self::Running => {
                let running = evidence.running.get(workload).into_iter().flatten();
                running.filter_map(|(name, held)| Some(*machines.get(name)?.end().min(held))).sum()
            }
            Self::Domains if *copies > 1 => machines.keys().filter_map(|machine| evidence.machines.get(machine.name())?.failure_domain.as_ref()).collect::<BTreeSet<_>>().len(),
            Self::Domains => 0,
            Self::Machines => machines.len(),
        }
    }
}

struct Comparison<'model> {
    model: Model<'model>,
    placed: BTreeMap<&'model Id<{ Kind::Machine }>, Vec<(&'model Demand, usize)>>,
    prices: BTreeMap<&'model Id<{ Kind::Machine }>, Option<&'model Price>>,
}

impl<'model> Comparison<'model> {
    fn score(&self, demand: &Demand) -> Vec<usize> { Goal::VARIANTS.iter().map(|goal| goal.score(demand, self.model.evidence)).collect() }

    fn other_assignments(&self, machine: &Id<{ Kind::Machine }>, workload: &Address) -> impl Iterator<Item = (&'model Demand, usize)> {
        self.placed.get(machine).into_iter().flatten().copied().filter(move |(demand, _)| demand.workload != *workload)
    }

    fn conflict(&self, moved: &Demand, to: &Id<{ Kind::Machine }>) -> Option<PlacementConflict> {
        let here = self.other_assignments(to, &moved.workload).chain(moved.hosts().filter(|(machine, _)| *machine == to).map(|(_, copies)| (moved, copies))).collect_vec();
        let used = self.placed.keys().copied().filter(|machine| self.other_assignments(machine, &moved.workload).next().is_some()).chain(moved.machines.keys()).collect::<BTreeSet<_>>();
        let crowded = self.model.crowded(to, &here).next().or_else(|| self.model.charged(used.iter().copied()).next());
        crowded.or_else(|| Model { workloads: &self.model.workloads.with_adjacent_workloads(moved.clone()), ..self.model }.misplaced().next())
    }

    fn cost_delta(&self, placed: &Demand, (from, copies): (&Id<{ Kind::Machine }>, usize), to: &Id<{ Kind::Machine }>) -> Option<Decimal> {
        let charged = |machine: &Id<{ Kind::Machine }>| self.prices.get(machine).copied().filter(|_| self.other_assignments(machine, &placed.workload).next().is_none());
        let (opened, closed) = (charged(to), charged(from).filter(|_| copies == 1));
        let rate = |price: Option<&Price>| price.map_or(Decimal::ZERO, |price| price.per_second);
        match incomparable(&self.prices) {
            Some(_) => opened.or(closed).is_none().then_some(Decimal::ZERO),
            None => rate(opened.flatten()).checked_sub(rate(closed.flatten())),
        }
    }

    fn evaluate_alternative(&self, placed: &Demand, to: &Id<{ Kind::Machine }>) -> Option<Passed> {
        let moves = placed.hosts().map(|(from, copies)| {
            let left = placed.hosts().map(|(host, held)| (host.clone(), held - usize::from(host == from))).filter(|(_, held)| *held > 0);
            let moved = placed.clone().assigned(left.chain([(to.clone(), 1)]));
            self.conflict(&moved, to).map_or_else(|| Ok((self.score(&moved), self.cost_delta(placed, (from, copies), to).map(Reverse))), Err)
        });
        let (best, first_conflict) = moves.fold((None, None), |(best, first_conflict), alternative| match alternative {
            Ok(score) => (best.max(Some(score)), first_conflict),
            Err(conflict) => (best, first_conflict.or(Some(conflict))),
        });
        let nearest = best.map(|(reached, added)| {
            let changed = Goal::VARIANTS.iter().zip(self.score(placed).into_iter().zip(reached)).find(|(_, (held, kept))| held != kept);
            match (changed, added) {
                (Some((&goal, (held, kept))), _) if kept < held => Passed::Fewer { goal, held, kept },
                (None, Some(Reverse(added))) if let Some(price) = self.prices.get(to).copied().flatten().filter(|_| added > Decimal::ZERO) =>
                    Passed::Costs(Price { per_second: added, ..price.clone() }),
                (None, None) if let Some((&machine, price)) = incomparable(&self.prices) => Passed::Incomparable { machine: machine.clone(), price: price.cloned() },
                (Some(_), _) => Passed::Better,
                (None, Some(Reverse(added))) if added < Decimal::ZERO => Passed::Better,
                (None, _) => Passed::Equal,
            }
        });
        nearest.or_else(|| first_conflict.map(Passed::Refused))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'model> Model<'model> {
    pub(super) fn choices(&self, solved: &'model Workloads) -> BTreeMap<Address, Choice> {
        let eligible = self.workloads.requested.values().map(|demand| self.choice(demand)).collect_vec();
        let prices = self.prices(eligible.iter().flat_map(|eligible| eligible.feasible.keys().copied()));
        let model = Model { workloads: solved, ..*self };
        let comparison = Comparison { model, placed: by_machine(model.placed()), prices };
        let choices = eligible.into_iter().filter_map(|Eligible { demand, feasible, excluded }| {
            let assigned = solved.requested.get(&demand.workload)?;
            let refused = excluded.into_iter().map(|(machine, (_, conflict))| (machine.clone(), Passed::Refused(conflict)));
            let unassigned = feasible.into_keys().filter(|machine| !assigned.machines.contains_key(*machine));
            let open = unassigned.filter_map(|machine| Some((machine.clone(), comparison.evaluate_alternative(assigned, machine)?)));
            let on = assigned.hosts().map(|(machine, copies)| (machine.clone(), copies)).collect();
            Some((demand.workload.clone(), Choice { on, passed: refused.chain(open).collect() }))
        });
        choices.collect()
    }
}

fn serialize_conflict<S: Serializer>(conflict: &PlacementConflict, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(conflict) }
