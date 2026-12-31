use core::{cmp::Reverse, fmt};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_costs::rates::{Period, Rate};

use super::model::{Aim, Goal, Model, Seat, Solution, incomparable};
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
    Costs(Rate),
    #[display(
        "it would serve as well, and cost did not decide because {machine} {}",
        rate.map_or_else(|| "has no known price".to_owned(), |rate| format!("costs {rate}, which does not compare with the other prices"))
    )]
    Incomparable { machine: Id<{ Kind::Machine }>, rate: Option<Rate> },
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
    fn values(&self, domain: &Domain) -> Vec<i128> { self.objectives.iter().map(|objective| objective.value(domain)).collect() }

    fn next_members(&self, solved: &Domain) -> BTreeSet<&ComputeTarget> {
        let (evidence, pools) = (&self.occupancy.evidence, &self.occupancy.fleet.pools);
        let is_closed = |machine: &ComputeTarget| evidence.availability(machine) == Availability::Unordered && self.opened.get(machine).is_none_or(|is_opened| solved.range(*is_opened).most == 0);
        pools.iter().flat_map(|pool| pool.members.iter().filter(|machine| is_closed(machine)).skip(1)).collect()
    }

    pub(super) fn choices(&self, Solution { domain: solved, rates, .. }: &Solution<'_>) -> BTreeMap<Address, Choice> {
        let later = self.next_members(solved);
        let copies = |seat: Seat| solved.range(seat.copies).least;
        let choices = self.occupancy.workloads.requested.keys().map(|workload| {
            let (on, without): (Vec<_>, Vec<_>) = self.seats(workload).partition(|(_, seat)| copies(*seat) > 0);
            let passed = without.into_iter().filter(|(target, _)| !on.is_empty() && !later.contains(*target));
            let passed = passed.filter_map(|(target, to)| Some((target.try_as_machine_ref()?.clone(), self.passed(solved, rates, workload, &on, (target, to))?))).collect();
            (workload.clone(), Choice { on: on.iter().filter_map(|(target, seat)| Some((target.try_as_machine_ref()?.clone(), copies(*seat) as usize))).collect(), passed })
        });
        choices.filter(|(_, choice)| !choice.on.is_empty()).collect()
    }

    fn passed(&self, solved: &Domain, rates: &BTreeMap<&ComputeTarget, Option<Rate>>, workload: &Address, on: &[(&ComputeTarget, Seat)], (machine, to): (&ComputeTarget, Seat)) -> Option<Passed> {
        let moves = on.iter().map(|(_, from)| {
            let left = solved.range(from.copies).least.saturating_sub(1);
            let (moved, refuted) = self.program.narrowed(solved, [(from.copies, Range::exactly(left)), (to.copies, Range::exactly(1))]);
            let refusal = refuted.map(|row| self.conflict(row, &moved));
            refusal.map_or_else(|| Ok((self.values(&moved), self.added_cost(rates, solved, &moved).map(Reverse), moved)), Err)
        });
        let (reachable, refused): (Vec<_>, Vec<_>) = moves.partition_result();
        let Some((reached, added, domain)) = reachable.into_iter().max_by(|(left, less, _), (right, more, _)| (left, less).cmp(&(right, more))) else {
            return refused.into_iter().next().map(Passed::Refused);
        };
        let changed = self.objectives.iter().zip(self.values(solved)).zip(reached).find(|((_, held), kept)| held != kept);
        Some(match (changed, added) {
            (Some(((_, held), kept)), _) if kept > held => Passed::Better,
            (Some(((objective, _), _)), _) => match objective.aim {
                Aim::Goal(goal) => Passed::Fewer { goal, held: objective.part(solved, workload), kept: objective.part(&domain, workload) },
                Aim::Members if let Some(pool) = self.occupancy.fleet.pool(machine) => Passed::Member(pool.id.clone()),
                Aim::Drained => Passed::Cordoned,
                Aim::Demand | Aim::Members => Passed::Equal,
            },
            (None, None) => incomparable(rates).and_then(|(machine, rate)| Some(Passed::Incomparable { machine: machine.try_as_machine_ref()?.clone(), rate })).unwrap_or(Passed::Equal),
            (None, Some(Reverse(added))) if added < Decimal::ZERO => Passed::Better,
            (None, Some(Reverse(added))) =>
                rates.values().flatten().next().filter(|_| !added.is_zero()).and_then(|rate| Rate::new(added, rate.currency(), Period::Hour).ok()).map_or(Passed::Equal, Passed::Costs),
        })
    }

    fn added_cost(&self, rates: &BTreeMap<&ComputeTarget, Option<Rate>>, before: &Domain, after: &Domain) -> Option<Decimal> {
        let is_open = |domain: &Domain, machine: &ComputeTarget| self.opened.get(machine).is_some_and(|is_opened| domain.range(*is_opened).least > 0);
        let changed = rates.iter().filter(|(machine, _)| is_open(before, machine) != is_open(after, machine)).collect_vec();
        let added = |(machine, rate): (&&ComputeTarget, &Option<Rate>)| {
            let hourly = rate.map_or(Decimal::ZERO, Rate::hourly);
            if is_open(after, machine) { hourly } else { -hourly }
        };
        (changed.is_empty() || incomparable(rates).is_none()).then(|| changed.into_iter().map(added).sum())
    }

    pub(super) fn unmet(&self, Solution { domain: solved, interruption, .. }: &Solution<'_>) -> BTreeMap<Address, Unmet> {
        let later = self.next_members(solved);
        let count = |seat: Seat| solved.range(seat.copies).least;
        let missing = self.occupancy.workloads.requested.iter().filter_map(|(workload, demand)| {
            let (desired, placed) = (demand.scale?.desired as usize, self.seats(workload).map(|(_, seat)| count(seat) as usize).sum::<usize>());
            (placed < desired).then_some((workload, desired, placed))
        });
        let unmet = missing.map(|(workload, desired, placed)| {
            let tried = self.seats(workload).filter(|(target, _)| !later.contains(*target)).map(|(target, seat)| {
                let (more, refuted) = self.program.narrowed(solved, [(seat.copies, Range::exactly(count(seat) + 1))]);
                (target, refuted.map(|row| self.conflict(row, &more)))
            });
            let (targets, limits): (BTreeSet<_>, Vec<_>) = tried.unzip();
            let used = self.occupancy.fleet.pools.iter().filter(|pool| {
                let is_opened = |machine: &ComputeTarget| self.opened.get(machine).is_some_and(|is_opened| solved.range(*is_opened).least > 0);
                pool.members.iter().any(|member| targets.contains(member)) && pool.members.iter().all(is_opened)
            });
            let used = used.map(|pool| PlacementConflict::Members { pool: pool.id.clone(), members: pool.members.len() });
            let untried = interruption.filter(|_| limits.contains(&None)).map(PlacementConflict::Untried);
            let limits = limits.iter().flatten().cloned().chain(used).chain(untried).unique_by(ToString::to_string).collect();
            (workload.clone(), Unmet { desired, placed, limits })
        });
        unmet.collect()
    }
}
