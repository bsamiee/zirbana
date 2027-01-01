use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_costs::rates::{Cost, Period, Rate};

use super::model::{Aim, Goal, Model, Seat, Solution, distinct, unsuitable};
use super::program::{Domain, Range};
use crate::errors::PlacementConflict;
use crate::inventory::Availability;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Passed {
    #[display("{_0}")]
    Refused(PlacementConflict),
    #[display("it is cordoned, and its copies leave it")]
    Cordoned,
    #[display("it would take one more member of {_0}")]
    Member(Id<{ Kind::MachinePool }>),
    #[display("it would keep {kept} of {held} {goal}")]
    Fewer { goal: Goal, held: usize, kept: usize },
    #[display("it would cost {_0} more")]
    Costs(Cost),
    #[display(
        "it would serve as well, and cost did not decide because {machine} {}",
        cost.map_or_else(|| "has no known price".to_owned(), |cost| format!("costs {cost}, which does not compare with the other prices"))
    )]
    Incomparable { machine: Id<{ Kind::Machine }>, cost: Option<Cost> },
    #[display("it would serve as well")]
    Equal,
    #[display("it would serve better, and the search did not reach it")]
    Better,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema, zirbana::Rewrite)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "UnmetCopies")]
#[display("{placed} of {desired} copies have a machine{}", limits.iter().format_with("", |limit, line| line(&format_args!("\n  {limit}"))))]
pub struct Unmet {
    pub desired: usize,
    pub placed: usize,
    pub limits: Vec<PlacementConflict>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Model<'_> {
    pub(super) fn choices(&self, solution: &Solution<'_>) -> BTreeMap<Address, Choice> {
        let solved = &solution.domain;
        let later = self.next_members(solved);
        let copies = |seat: Seat| solved.range(seat.copies).least;
        let choices = self.occupancy.workloads.requested.keys().map(|workload| {
            let (on, without): (Vec<_>, Vec<_>) = self.seats(workload).partition(|(_, seat)| copies(*seat) > 0);
            let passed = without.into_iter().filter(|(target, _)| !on.is_empty() && !later.contains(*target));
            let passed = passed.filter_map(|(target, to)| Some((target.try_as_machine_ref()?.clone(), self.passed(solution, workload, &on, (target, to))?))).collect();
            (workload.clone(), Choice { on: on.iter().filter_map(|(target, seat)| Some((target.try_as_machine_ref()?.clone(), copies(*seat) as usize))).collect(), passed })
        });
        choices.filter(|(_, choice)| !choice.on.is_empty()).collect()
    }

    pub(super) fn unmet(&self, Solution { domain: solved, interruption, .. }: &Solution<'_>) -> BTreeMap<Address, Unmet> {
        let (later, fleet) = (self.next_members(solved), &self.occupancy.fleet);
        let count = |seat: Seat| solved.range(seat.copies).least;
        let missing = self.occupancy.workloads.requested.iter().filter_map(|(workload, demand)| {
            let (desired, placed) = (demand.scale?.desired as usize, self.seats(workload).map(|(_, seat)| count(seat) as usize).sum::<usize>());
            (placed < desired).then_some((workload, desired, placed))
        });
        let unmet = missing.map(|(workload, desired, placed)| {
            let tried = self.seats(workload).filter(|(target, _)| !later.contains(*target)).map(|(target, seat)| {
                let (more, refuted) = self.program.narrowed(solved, [(seat.copies, Range::exactly(count(seat) + 1))]);
                (target, refuted.map(|row| row.conflict(&more)))
            });
            let (targets, limits): (BTreeSet<_>, Vec<_>) = tried.unzip();
            let used = fleet.environment.machine_pools.iter().map(|pool| (pool, fleet.members(pool))).filter(|(_, members)| {
                let is_opened = |machine: &ComputeTarget| self.opened.get(machine).is_some_and(|is_opened| solved.range(*is_opened).least > 0);
                members.iter().any(|member| targets.contains(member)) && members.iter().all(is_opened)
            });
            let used = used.map(|(pool, members)| PlacementConflict::Members { pool: pool.id.clone(), members: members.len() });
            let untried = interruption.filter(|_| limits.contains(&None)).map(PlacementConflict::Untried);
            let limits = limits.iter().flatten().cloned().chain(used).chain(untried);
            (workload.clone(), Unmet { desired, placed, limits: distinct(limits) })
        });
        unmet.collect()
    }

    fn values(&self, Solution { domain: solved, cost, .. }: &Solution<'_>, domain: &Domain) -> Vec<i128> {
        let changed = || self.opened.iter().filter(|(machine, is_opened)| solved.range(**is_opened).least != domain.range(**is_opened).least && self.occupancy.is_vacant(machine));
        let spent = cost.as_ref().map_or_else(|_| -(changed().count() as i128), |cost| cost.value(domain));
        self.objectives.iter().map(|objective| objective.value(domain)).chain([spent]).collect()
    }

    fn next_members(&self, solved: &Domain) -> BTreeSet<ComputeTarget> {
        let (evidence, fleet) = (&self.occupancy.evidence, &self.occupancy.fleet);
        let is_closed = |machine: &ComputeTarget| evidence.availability(machine) == Availability::Unordered && self.opened.get(machine).is_none_or(|is_opened| solved.range(*is_opened).most == 0);
        fleet.environment.machine_pools.iter().flat_map(|pool| fleet.members(pool).into_iter().filter(is_closed).skip(1)).collect()
    }

    fn passed(&self, solution: &Solution<'_>, workload: &Address, on: &[(&ComputeTarget, Seat)], (machine, to): (&ComputeTarget, Seat)) -> Option<Passed> {
        if self.program.domain().range(to.copies).most == 0 {
            let (demand, machine) = (self.occupancy.workloads.requested.get(workload)?, machine.try_as_machine_ref()?);
            return self.occupancy.unsuitable(workload, demand, machine).map(|reason| Passed::Refused(unsuitable(workload, machine, reason)));
        }
        let Solution { domain: solved, cost, .. } = solution;
        let moves = on.iter().map(|(_, from)| {
            let left = solved.range(from.copies).least.saturating_sub(1);
            let (moved, refuted) = self.program.narrowed(solved, [(from.copies, Range::exactly(left)), (to.copies, Range::exactly(1))]);
            let refusal = refuted.map(|row| row.conflict(&moved));
            refusal.map_or_else(|| Ok((self.values(solution, &moved), moved)), Err)
        });
        let (reachable, refused): (Vec<_>, Vec<_>) = moves.partition_result();
        let Some((reached, domain)) = reachable.into_iter().max_by(|(left, _), (right, _)| left.cmp(right)) else {
            return refused.into_iter().next().map(Passed::Refused);
        };
        let aims = self.objectives.iter().map(Ok).chain([cost.as_ref()]);
        let Some((aim, (held, kept))) = aims.zip(iter::zip(self.values(solution, solved), reached)).find(|(_, (held, kept))| held != kept) else { return Some(Passed::Equal) };
        Some(match aim {
            _ if kept > held => Passed::Better,
            Err((machine, cost)) => Passed::Incomparable { machine: machine.try_as_machine_ref()?.clone(), cost: *cost },
            Ok(objective) => match objective.aim {
                Aim::Goal(goal) => Passed::Fewer { goal, held: objective.part(solved, workload), kept: objective.part(&domain, workload) },
                Aim::Members if let Some(pool) = self.occupancy.fleet.pool(machine) => Passed::Member(pool.clone()),
                Aim::Cost(Some(currency)) => Passed::Costs(Rate { amount: Decimal::try_from_i128_with_scale(held - kept, 9).ok()?.normalize(), currency, per: Period::Hour }.into()),
                Aim::Drained => Passed::Cordoned,
                Aim::Demand | Aim::Members | Aim::Cost(None) => Passed::Equal,
            },
        })
    }
}
