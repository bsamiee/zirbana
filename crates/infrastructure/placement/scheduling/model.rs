use core::{iter, net::Ipv4Addr};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools, chain};
use nonempty_collections::NEVec;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use zirbana::errors::{Site, Subject, grouped};
use zirbana::machine::MachinePool;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_costs::quotas::{QuotaDemand, Slots};
use zirbana_costs::rates::Cost;

use super::SearchLimits;
use super::occupancy::{Occupancy, proxy};
use super::program::{Domain, Program, Range, Row, Variable, whole};
use super::workloads::{Demand, Prerequisite, Scale, Workloads};
use crate::candidates::Assignment;
use crate::dependencies::Link;
use crate::errors::{Interruption, PlacementConflict, PlanError, UnsuitableReason, require_empty};
use crate::inventory::{Availability, Resource};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [GOALS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Goal {
    #[display("failure domains")]
    Domains,
    #[display("machines")]
    Machines,
    #[display("running copies")]
    Running,
    #[display("callers beside the process they call")]
    Callers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Aim {
    Demand,
    Drained,
    Members,
    Goal(Goal),
}

#[derive(Debug, Clone)]
pub(super) struct Term<'held> {
    pub of: BTreeSet<&'held Address>,
    pub variable: Variable,
    pub weight: i128,
}

#[derive(Debug, Clone)]
pub(super) struct Objective<'held> {
    pub aim: Aim,
    pub terms: Vec<Term<'held>>,
}

impl Objective<'_> {
    fn weights(&self) -> BTreeMap<Variable, i128> { self.terms.iter().map(|term| (term.variable, term.weight)).into_grouping_map().sum().into_iter().collect() }

    pub(super) fn value(&self, domain: &Domain) -> i128 { self.terms.iter().map(|term| term.weight * i128::from(domain.range(term.variable).least)).sum() }

    pub(super) fn part(&self, domain: &Domain, workload: &Address) -> usize {
        let own = self.terms.iter().filter(|term| term.weight > 0 && term.of.contains(workload));
        own.map(|term| domain.range(term.variable).least as usize).sum()
    }
}

// --- [SOLUTIONS]

#[derive(Debug, Clone)]
pub(super) struct Solution<'held> {
    pub domain: Domain,
    pub costs: BTreeMap<&'held ComputeTarget, Option<Cost>>,
    pub interruption: Option<Interruption>,
}

// --- [MODELS]

#[derive(Debug, Clone, Copy)]
pub(super) struct Seat {
    pub copies: Variable,
    pub is_taken: Variable,
}

#[derive(Debug)]
pub(super) struct Requested<'held> {
    pub demand: &'held Demand,
    pub seats: BTreeMap<&'held ComputeTarget, Seat>,
}

impl<'held> Requested<'held> {
    fn on_machines(&self) -> impl Iterator<Item = (&'held Id<{ Kind::Machine }>, &'held ComputeTarget, Seat)> {
        self.seats.iter().filter_map(|(&target, &seat)| Some((target.try_as_machine_ref()?, target, seat)))
    }

    fn total(&self, weight: i128) -> impl Iterator<Item = (Variable, i128)> { self.seats.values().map(move |seat| (seat.copies, weight)) }
}

pub(super) struct Model<'held> {
    pub occupancy: &'held Occupancy,
    pub program: Program<'held>,
    pub objectives: Vec<Objective<'held>>,
    pub opened: BTreeMap<&'held ComputeTarget, Variable>,
    requested: BTreeMap<&'held Address, Requested<'held>>,
    fronts: BTreeMap<&'held Address, Requested<'held>>,
    standing: Variable,
}

impl<'held> Model<'held> {
    pub(super) fn new(occupancy: &'held Occupancy) -> Self {
        let mut program = Program::new();
        let requested = occupancy.workloads.requested.iter().map(|(workload, demand)| {
            let seats = demand.targets.iter().map(|(target, &range)| {
                let copies = program.count(occupancy.range(workload, demand, target, range));
                (target, Seat { copies, is_taken: program.any(vec![copies]) })
            });
            (workload, Requested { demand, seats: seats.collect() })
        });
        let requested = requested.collect::<BTreeMap<_, _>>();

        let awake = requested.values().filter(|requested| !requested.demand.is_asleep());
        let taken = awake.flat_map(|requested| requested.on_machines().map(move |(_, machine, seat)| (machine, requested.demand.is_proxied, [seat.is_taken]))).collect_vec();
        let prepared = occupancy.prepared_fronts();
        let is_unfronted = |machine: &ComputeTarget| !prepared.contains(machine) && !occupancy.is_fronted(machine);
        let fronted = taken.iter().filter(|(machine, is_proxied, _)| *is_proxied && is_unfronted(machine));
        let [opened, fronts] = [taken.iter().collect_vec(), fronted.collect_vec()].map(|taken| {
            let taken = grouped::<_, _, Vec<_>>(taken.into_iter().map(|&(machine, _, taken)| (machine, taken)));
            taken.into_iter().map(|(machine, taken)| (machine, program.any(taken))).collect::<BTreeMap<_, _>>()
        });
        let standing = program.count(Range::exactly(1));
        let fronts = fronts.into_iter().chain(prepared.into_iter().map(|machine| (machine, standing))).filter_map(|(machine, front)| {
            let (proxy, demand) = occupancy.workloads.others.get_key_value(&proxy(machine.try_as_machine_ref()?))?;
            Some((proxy, Requested { demand, seats: BTreeMap::from([(machine, Seat { copies: front, is_taken: front })]) }))
        });
        let fronts = fronts.collect();

        let mut model = Self { occupancy, program, objectives: Vec::new(), opened, requested, fronts, standing };
        let ordered = model.ordered();
        let rows = chain!(model.located(), model.suited(), model.reached(), model.fitted(), model.published(), ordered, model.paid(), model.connected(), model.counted());
        let rows = rows.collect_vec();
        model.program.limit(rows);
        let interchangeable = model.interchangeable();
        model.program.open_in_order(interchangeable);
        model.objectives = model.aims();
        model
    }

    // --- [SEATS]

    fn awake(&self) -> impl Iterator<Item = (&'held Address, &Requested<'held>)> {
        self.requested.iter().filter(|(_, requested)| !requested.demand.is_asleep()).map(|(&workload, requested)| (workload, requested))
    }

    pub(super) fn seats(&self, workload: &Address) -> impl Iterator<Item = (&'held ComputeTarget, Seat)> {
        let awake = self.requested.get(workload).filter(|requested| !requested.demand.is_asleep());
        awake.into_iter().flat_map(|requested| &requested.seats).map(|(&target, &seat)| (target, seat))
    }

    fn hosts(&self, workload: &Address) -> Option<Vec<(Id<{ Kind::Machine }>, Variable)>> {
        let seated = self.requested.get(workload).map(|requested| requested.seats.iter().map(|(&target, seat)| (target.clone(), seat.is_taken)).collect_vec());
        let places = seated.or_else(|| Some(self.occupancy.place(workload)?.0.into_keys().map(|target| (target, self.standing)).collect()))?;
        let hosts = places.iter().map(|(target, seat)| Some(self.occupancy.fleet.hosts(target)?.into_iter().map(|machine| (machine.clone(), *seat)).collect_vec()));
        hosts.collect::<Option<Vec<_>>>().map(|hosts| hosts.concat())
    }

    // --- [CONSTRAINTS]

    fn located(&self) -> impl Iterator<Item = Row<'held>> {
        let Workloads { requested, others, required, .. } = &self.occupancy.workloads;
        required.iter().filter(move |workload| !requested.contains_key(*workload)).filter_map(move |workload| Some((workload, others.get(workload), self.occupancy.place(workload)?))).flat_map(
            |(workload, demand, on)| {
                let hosts = on.machines().collect::<BTreeSet<_>>();
                let is_exceeded = |demand: &Demand| !demand.is_task() && hosts.len() > demand.copies.most.max(1) as usize;
                let is_counted = matches!(workload.kind(), Kind::Instance | Kind::Volume | Kind::Daemon | Kind::Container);
                let ambiguous = hosts.first().filter(|_| is_counted && demand.is_some_and(is_exceeded)).map(|machine| (machine, UnsuitableReason::Ambiguous(hosts.iter().copied().cloned().collect())));
                let targets = demand.filter(|_| workload.kind() == Kind::Volume).map(|demand| demand.targets.keys().filter_map(ComputeTarget::try_as_machine_ref).collect_vec());
                let outside = targets.and_then(|targets| hosts.iter().find(|machine| !targets.contains(machine)));
                let outside = outside.map(|machine| (machine, UnsuitableReason::Outside));
                ambiguous.into_iter().chain(outside).map(|(machine, reason)| Row::stated([], -1, unsuitable(workload, machine, reason))).collect_vec()
            },
        )
    }

    fn suited(&self) -> impl Iterator<Item = Row<'held>> {
        let (occupancy, evidence) = (self.occupancy, &self.occupancy.evidence);
        self.requested.iter().filter(|(_, requested)| requested.on_machines().next().is_some()).flat_map(move |(&workload, requested)| {
            let (demand, known) = (requested.demand, evidence.workload(workload));
            let assigned = known.assigned.iter().flat_map(Assignment::running).filter(|(target, _)| evidence.availability(target) != Availability::Lost);
            let unfit = assigned.filter(|(target, copies)| demand.targets.get(*target).is_none_or(|range| copies.get() > range.most as usize));
            let unfit = unfit.filter_map(|(target, _)| Some(Row::stated([], -1, unsuitable(workload, target.try_as_machine_ref()?, UnsuitableReason::Recorded))));
            let limited = requested.on_machines().flat_map(|(machine, target, seat)| {
                let unsuited = occupancy.unsuitable(workload, demand, machine).map(|reason| (reason, seat.is_taken, 0));
                let cordoned = occupancy.is_cordoned(target).then(|| (UnsuitableReason::Cordoned, seat.copies, known.copies(target)));
                let shared = demand.scale.filter(|_| occupancy.fleet.is_member(machine));
                let shared = shared.map(|Scale { share: copies, .. }| (UnsuitableReason::Shared { copies }, seat.copies, copies));
                let limits = unsuited.into_iter().chain(cordoned.into_iter().chain(shared).filter(|_| !demand.is_asleep()));
                limits.map(|(reason, variable, most)| Row::stated([(variable, 1)], most as i128, unsuitable(workload, machine, reason))).collect_vec()
            });
            unfit.chain(limited).collect_vec()
        })
    }

    fn reached(&self) -> impl Iterator<Item = Row<'held>> {
        let Workloads { requested, prerequisites, .. } = &self.occupancy.workloads;
        let checked = prerequisites.iter().filter(move |Prerequisite { link, is_new }| *is_new || requested.contains_key(&link.from) || requested.contains_key(&link.to));
        checked.flat_map(move |prerequisite| self.paths(prerequisite))
    }

    fn paths(&self, prerequisite: &Prerequisite) -> Vec<Row<'held>> {
        let (Occupancy { workloads, evidence, fleet, .. }, Link { from, to, .. }) = (self.occupancy, &prerequisite.link);
        let answering = workloads.requested.get(to);
        let targets = match to.kind() {
            Kind::SharedFilesystem => Some(vec![(to.clone(), self.standing)]),
            _ if answering.is_some_and(Demand::is_asleep) => None,
            _ => self.hosts(to).map(|hosts| hosts.into_iter().map(|(machine, seat)| (Address::from(&machine), seat)).collect()),
        };
        let Some((sources, targets)) = self.hosts(from).zip(targets) else { return Vec::new() };
        let is_entrance = |machine: &Id<{ Kind::Machine }>, claim: &Site| prerequisite.is_entry() && Address::from(machine) == *to && claim.subject != Subject::from(to.clone());
        let is_taken = |machine: &Id<{ Kind::Machine }>, port| evidence.machines.get(machine).is_some_and(|limits| limits.is_taken(port, |_| true));
        let taken = fleet.ports.iter().find(|((machine, port), claim)| is_entrance(machine, claim) && is_taken(machine, *port));
        let taken = taken.map(|((machine, port), claim)| PlacementConflict::Taken { machine: machine.name().clone(), port: *port, claim: claim.clone() });
        let is_running = !targets.is_empty() || answering.is_some();
        let members = if to.kind() == Kind::Instance { answering.map_or(targets.len(), |demand| demand.copies.most as usize).max(1) } else { 1 } as i128;

        let stopped = (prerequisite.is_entry() && sources.is_empty()).then(|| Row::stated([], -1, PlacementConflict::Count { workload: from.clone(), copies: 1, assigned: 0 }));
        let rows = sources.into_iter().map(|(machine, source)| {
            let here = Address::from(&machine);
            let reached = targets.iter().filter(|(target, _)| taken.is_none() && self.occupancy.joins(prerequisite, &here, target)).map(|&(_, target)| (target, -1));
            let unreached = || PlacementConflict::Unreachable { workload: from.clone(), machine: machine.name().clone(), destination: to.clone(), is_running };
            Row::stated(iter::once((source, members)).chain(reached), 0, taken.clone().unwrap_or_else(unreached))
        });
        stopped.into_iter().chain(rows).collect()
    }

    fn fitted(&self) -> impl Iterator<Item = Row<'held>> {
        let occupancy = self.occupancy;
        let machines = self.opened.keys().chain(self.fronts.values().flat_map(|front| front.seats.keys())).copied().collect::<BTreeSet<_>>();
        let observed = machines.into_iter().filter_map(move |machine| Some((machine, occupancy.evidence.limits(machine)?)));
        observed.cartesian_product(Resource::VARIANTS).filter_map(move |((machine, limits), &resource)| {
            let front = self.fronts.iter().find_map(|(&proxy, front)| Some((proxy.clone(), front.seats.get(machine)?.copies, occupancy.amount(proxy, machine, limits, resource))));
            let front = front.filter(|(.., amount)| *amount > 0);
            let is_used = front.iter().map(|(_, copies, _)| *copies).chain(self.opened.get(machine).copied()).max_by_key(|variable| self.program.domain().range(*variable).least)?;
            let starting = self.awake().filter(|(workload, _)| resource == Resource::Disk || occupancy.invocations(workload, machine) == 0);
            let starting = starting.filter_map(|(workload, requested)| Some((workload.clone(), requested.seats.get(machine)?.copies, occupancy.amount(workload, machine, limits, resource))));
            let starting = starting.chain(front).filter(|(.., amount)| *amount > 0).collect_vec();

            let [held, busy] = occupancy.claims(machine, limits, resource);
            let [taken, invoked] = [&held, &busy].map(|claims| claims.iter().map(|(_, amount)| i128::from(*amount)).sum::<i128>());
            let room = (i128::from(limits.capacity(resource).unwrap_or_default()) - taken).max(0) - invoked;
            let terms = starting.iter().map(|&(_, copies, amount)| (copies, amount.into())).chain([(is_used, -room)]).collect_vec();
            let held = held.into_iter().chain(busy).filter(|(_, amount)| *amount > 0).collect::<BTreeMap<_, _>>();
            let others = Some(limits.occupied_bytes()).filter(|bytes| resource == Resource::Memory && *bytes > 0);
            Some(Row::new(terms, 0, move |domain, _| {
                let needed = starting.iter().map(|(workload, copies, amount)| (workload.clone(), amount.saturating_mul(domain.range(*copies).least.into())));
                let needed = needed.filter(|(_, amount)| *amount > 0).collect();
                PlacementConflict::Capacity { machine: name(machine).clone(), resource, needed, held: held.clone(), observed: limits.capacity(resource), others }
            }))
        })
    }

    fn published(&self) -> impl Iterator<Item = Row<'held>> {
        let occupancy = self.occupancy;
        let at = |workload: &Address| Site::from(workload.clone()).key("port");
        let claims = self.awake().flat_map(|(workload, Requested { demand, seats })| {
            let seats = seats.iter().cartesian_product(&demand.ports);
            seats.map(move |((&machine, seat), &port)| ((machine, port), [(at(workload), seat.is_taken)]))
        });
        grouped::<_, _, Vec<_>>(claims).into_iter().flat_map(move |((machine, port), starting)| {
            let reserved = machine.try_as_machine_ref().and_then(|on| occupancy.fleet.ports.get(&(on.clone(), port))).cloned();
            let held = occupancy.listeners(machine, port).map(at).chain(reserved).collect_vec();
            let is_blocked = occupancy.evidence.limits(machine).is_some_and(|limits| limits.is_taken(port, |address| address.is_unspecified() || address == Ipv4Addr::LOCALHOST));
            let blocked = starting.iter().filter(|_| is_blocked).map(|(claim, is_taken)| {
                let conflict = PlacementConflict::Taken { machine: name(machine).clone(), port, claim: claim.clone() };
                Row::stated([(*is_taken, 1)], 0, conflict)
            });
            let blocked = blocked.collect_vec();
            let (terms, free) = (starting.iter().map(|&(_, is_taken)| (is_taken, 1)).collect_vec(), held.is_empty().into());
            let shared = Row::new(terms, free, move |domain, _| {
                let claims = starting.iter().filter(|(_, is_taken)| domain.range(*is_taken).least > 0).map(|(claim, _)| claim).chain(&held);
                PlacementConflict::Port { machine: name(machine).clone(), port, claims: claims.cloned().collect() }
            });
            iter::chain([shared], blocked)
        })
    }

    fn ordered(&mut self) -> Vec<Row<'held>> {
        let Occupancy { evidence, fleet, .. } = self.occupancy;
        let Self { program, opened, .. } = self;
        let is_optional = |target: &ComputeTarget| fleet.pool(target).is_some() && evidence.availability(target) == Availability::Unordered;
        let optional = |order: &Address| ComputeTarget::try_from(order).ok().filter(is_optional);
        let rows = evidence.quotas.iter().map(|quota| {
            let (members, certain): (Vec<_>, Vec<_>) = quota.required.iter().partition_map(|(order, &units)| match optional(order) {
                Some(machine) => Either::Left((opened.get(&machine).copied(), i128::from(units))),
                None => Either::Right(i128::from(units)),
            });
            let reserved = quota.slots.iter().map(|Slots { orders, available, units }| {
                let (members, certain): (Vec<_>, Vec<_>) = orders.iter().partition_map(|order| match optional(order) {
                    Some(machine) => Either::Left(opened.get(&machine).copied()),
                    None => Either::Right(order),
                });
                let used = (*available).min(certain.len() as u64);
                let left = u32::try_from(available - used).unwrap_or(u32::MAX);
                (program.least(left, vec![(members.into_iter().flatten().collect(), left)]), i128::from(*units), i128::from(used))
            });
            let reserved = reserved.collect_vec();
            let required = certain.into_iter().sum::<i128>() - reserved.iter().map(|(_, units, used)| units * used).sum::<i128>();
            let ordering = members.into_iter().filter_map(|(is_opened, units)| Some((is_opened?, units)));
            let terms = ordering.chain(reserved.iter().map(|&(filled, units, _)| (filled, -units)));
            Row::new(terms, i128::from(quota.remaining) - required, move |_, excess| {
                let QuotaDemand { scope, name, remaining, .. } = quota;
                PlacementConflict::Quota { scope: scope.clone(), name: name.clone(), required: remaining.saturating_add(excess), remaining: *remaining }
            })
        });
        rows.collect()
    }

    fn paid(&self) -> impl Iterator<Item = Row<'held>> {
        let Occupancy { evidence, fleet, .. } = self.occupancy;
        fleet.environment.machine_pools.iter().filter_map(|pool| Some((pool, pool.spend?))).flat_map(move |(pool, spend)| {
            let (unpriced, priced): (Vec<_>, Vec<_>) = self.orderable(pool).partition_map(|(machine, is_opened)| {
                let count = evidence.limits(machine).and_then(|limits| limits.cost?.count_within(spend));
                count.map_or(Either::Left((machine, is_opened)), |count| Either::Right((is_opened, count)))
            });
            let unpriced = unpriced.into_iter().map(|(machine, is_opened)| {
                let conflict = PlacementConflict::Unpriced { pool: pool.id.clone(), machine: name(machine).clone(), currency: spend.currency };
                Row::stated([(is_opened, 1)], 0, conflict)
            });
            let allowed = priced.iter().map(|(_, count)| *count).min().unwrap_or(u64::MAX);
            let billed = fleet.members(pool).iter().filter(|machine| evidence.availability(machine).is_billed()).count() as u64;
            let spent = PlacementConflict::Spend { pool: pool.id.clone(), members: usize::try_from(allowed).unwrap_or(usize::MAX) };
            let spent = Row::stated(priced.into_iter().map(|(is_opened, _)| (is_opened, 1)), allowed.saturating_sub(billed).into(), spent);
            unpriced.chain([spent]).collect_vec()
        })
    }

    fn orderable(&self, pool: &MachinePool) -> impl Iterator<Item = (&'held ComputeTarget, Variable)> {
        let members = self.occupancy.fleet.members(pool).into_iter().filter_map(move |machine| self.opened.get_key_value(&machine)).map(|(&machine, &is_opened)| (machine, is_opened));
        members.filter(move |(machine, _)| self.occupancy.evidence.availability(machine) == Availability::Unordered)
    }

    fn interchangeable(&self) -> Vec<[Variable; 2]> {
        let Occupancy { evidence, fleet, .. } = self.occupancy;
        let offered = |machine: &ComputeTarget| self.awake().map(|(_, requested)| requested.seats.get(machine).map(|seat| self.program.domain().range(seat.copies))).collect_vec();
        let is_alike = |one: &ComputeTarget, next: &ComputeTarget| evidence.limits(one) == evidence.limits(next) && offered(one) == offered(next);
        let pairs = fleet.environment.machine_pools.iter().flat_map(|pool| {
            let members = self.orderable(pool).collect_vec();
            let following = |at: usize, one: &ComputeTarget| members.iter().skip(at + 1).find(|(next, _)| is_alike(one, next)).map(|&(_, next)| next);
            members.iter().enumerate().filter_map(|(at, &(machine, first))| Some([first, following(at, machine)?])).collect_vec()
        });
        pairs.collect()
    }

    fn connected(&self) -> impl Iterator<Item = Row<'held>> {
        let Occupancy { evidence, workloads, .. } = self.occupancy;
        evidence.workloads.iter().filter_map(|(database, known)| Some((database, known.connections?))).map(move |(database, most)| {
            let clients = workloads.uses.iter().filter(|(client, used)| used == database && client.kind() != Kind::Instance).map(|(client, _)| client).collect::<BTreeSet<_>>();
            let running = self.occupancy.staying().filter(|(workload, _)| clients.contains(workload)).map(|(_, on)| on.copies()).sum::<usize>();
            let starting = self.awake().filter(|(workload, _)| clients.contains(workload)).flat_map(|(_, requested)| requested.total(1));
            Row::new(starting, (most as i128 - running as i128).max(0), move |_, excess| {
                let copies = most.saturating_add(usize::try_from(excess).unwrap_or(usize::MAX));
                PlacementConflict::Connections { database: database.clone(), copies, most }
            })
        })
    }

    fn counted(&self) -> impl Iterator<Item = Row<'held>> {
        self.requested.iter().flat_map(|(&workload, requested)| {
            let (Range { least, most }, seats) = (requested.demand.seated(), requested.seats.values().map(|seat| seat.copies).collect_vec());
            let refusal = move |domain: &Domain, _: u64| {
                let assigned = seats.iter().map(|copies| domain.range(*copies).most as usize).sum();
                PlacementConflict::Count { workload: workload.clone(), copies: least as usize, assigned }
            };
            [(-1, -i128::from(least)), (1, most.into())].map(|(weight, bound)| Row::new(requested.total(weight), bound, refusal.clone()).counting(workload))
        })
    }

    // --- [OBJECTIVES]

    fn aims(&mut self) -> Vec<Objective<'held>> {
        let (occupancy, Occupancy { evidence, workloads, fleet, .. }) = (self.occupancy, self.occupancy);
        let everything = |variable: Variable, weight: i128| Term { of: BTreeSet::new(), variable, weight };
        let own = |workload: &'held Address, variable: Variable| Term { of: BTreeSet::from([workload]), variable, weight: 1 };

        let ranges = self.requested.values().filter(|Requested { demand, .. }| demand.copies.least < demand.copies.most);
        let ranges = ranges.map(|Requested { demand, seats }| (seats.values().map(|seat| seat.copies).collect_vec(), demand.copies.most)).collect_vec();
        let most = Objective { aim: Aim::Demand, terms: ranges.iter().flat_map(|(copies, _)| copies).map(|&copies| everything(copies, 1)).collect() };
        let fairest = (ranges.len() > 1).then(|| self.program.least(1_000, ranges));
        let fairest = Objective { aim: Aim::Demand, terms: fairest.map(|part| everything(part, 1)).into_iter().collect() };

        let seats = self.awake().flat_map(|(workload, requested)| requested.on_machines().map(move |(_, machine, seat)| (workload, machine, seat))).collect_vec();
        let cordoned = seats.iter().filter(|(_, machine, _)| occupancy.is_cordoned(machine));
        let drained = Objective { aim: Aim::Drained, terms: cordoned.map(|(.., seat)| everything(seat.copies, -1)).collect() };
        let kept = fleet.environment.machine_pools.iter().flat_map(|pool| occupancy.kept(pool)).collect::<BTreeSet<_>>();
        let is_extra = |machine: &ComputeTarget| fleet.pool(machine).is_some() && !kept.contains(machine);
        let closed = [Availability::Unordered, Availability::Retiring, Availability::Ordered, Availability::Active].map(|state| {
            let members = self.opened.iter().filter(|(machine, _)| is_extra(machine) && evidence.availability(machine) == state);
            Objective { aim: Aim::Members, terms: members.map(|(_, &is_opened)| everything(is_opened, -1)).collect() }
        });

        let several = seats.iter().copied().filter(|(workload, ..)| self.requested.get(workload).is_some_and(|requested| requested.demand.copies.most > 1)).collect_vec();
        let lasting = several.iter().copied().filter(|(_, machine, _)| !is_extra(machine)).collect_vec();
        let mut apart = |seats: Vec<(&'held Address, &'held ComputeTarget, Seat)>| {
            let domains = seats.iter().filter_map(|&(workload, machine, seat)| Some(((workload, evidence.limits(machine)?.failure_domain.as_ref()?), [seat.is_taken])));
            let domains = grouped::<_, _, Vec<_>>(domains).into_iter().map(|((workload, _), taken)| own(workload, self.program.any(taken))).collect();
            [(Goal::Domains, domains), (Goal::Machines, seats.into_iter().map(|(workload, _, seat)| own(workload, seat.is_taken)).collect())]
        };
        let everywhere = apart(if lasting.len() < several.len() { several } else { Vec::new() });
        let lasting = apart(lasting);
        let running = seats.iter().map(|&(workload, machine, seat)| (workload, seat, whole(evidence.workload(workload).copies(machine)))).filter(|(.., held)| *held > 0);
        let running = running.map(|(workload, seat, held)| own(workload, self.program.least(held, vec![(vec![seat.copies], held)]))).collect();
        let calls = workloads.calls().filter(|call| call.iter().any(|workload| workloads.requested.contains_key(*workload)));
        let callers = calls.flat_map(|call| self.beside(call)).collect();
        let goals = lasting.into_iter().chain([(Goal::Running, running)]).chain(everywhere).chain([(Goal::Callers, callers)]);
        let goals = goals.map(|(goal, terms)| Objective { aim: Aim::Goal(goal), terms });
        [fairest, most, drained].into_iter().chain(closed).chain(goals).filter(|objective| !objective.terms.is_empty()).collect()
    }

    fn beside(&mut self, of @ [caller, _]: [&'held Address; 2]) -> Vec<Term<'held>> {
        let [from, at] = of.map(|workload| self.hosts(workload).unwrap_or_default().into_iter().collect::<BTreeMap<_, _>>());
        let leaving = self.seats(caller).map(|(_, seat)| (seat.is_taken, -1)).collect_vec();
        let joined = at.into_iter().filter_map(|(host, at)| Some(self.program.least(1, vec![(vec![at], 1), (vec![*from.get(&host)?], 1)]))).collect_vec();
        joined.into_iter().map(|both| (both, 1)).chain(leaving).map(|(variable, weight)| Term { of: BTreeSet::from(of), variable, weight }).collect()
    }

    pub(super) fn costs(&self, domain: &Domain) -> BTreeMap<&'held ComputeTarget, Option<Cost>> {
        let vacant = self.opened.iter().filter(|(machine, is_opened)| domain.range(**is_opened).most > 0 && self.occupancy.is_vacant(machine));
        vacant.filter_map(|(&machine, _)| Some((machine, self.occupancy.evidence.limits(machine)?.cost))).collect()
    }

    fn cost(&self, costs: &BTreeMap<&'held ComputeTarget, Option<Cost>>) -> BTreeMap<Variable, i128> {
        costs.iter().filter(|_| incomparable(costs).is_none()).filter_map(|(machine, cost)| Some((*self.opened.get(machine)?, -nanos((*cost)?)))).collect()
    }

    // --- [ELIGIBILITY]

    fn alone(&self) -> Domain {
        let domain = self.program.domain();
        let seats = self.awake().flat_map(|(_, requested)| requested.on_machines());
        self.program.narrowed(domain, seats.map(|(.., seat)| (seat.copies, Range { least: 0, ..domain.range(seat.copies) }))).0
    }

    fn eligible(&self, alone: &Domain, requested: &Requested<'held>) -> BTreeMap<&'held ComputeTarget, Result<Range, PlacementConflict>> {
        let most = requested.demand.seated().most;
        let ranges = requested.on_machines().map(|(_, machine, Seat { copies, .. })| {
            let Range { least, most: here } = self.program.domain().range(copies);
            let others = requested.on_machines().filter(|(_, other, _)| *other != machine).map(|(.., other)| (other.copies, Range::up_to(alone.range(other.copies).most.min(most.saturating_sub(1)))));
            let (tried, refuted) = self.program.narrowed(alone, others.chain([(copies, Range { least: least.max(1), most: here.max(1) })]));
            let refusal = refuted.filter(|_| here > 0).map(|row| row.conflict(&tried));
            (machine, refusal.map_or_else(|| Ok(Range { least, most: self.program.most(&tried, copies).min(here) }), Err))
        });
        ranges.collect()
    }

    fn tightened(&self) -> Result<Domain, PlanError> {
        let (domain, alone) = (self.program.domain(), self.alone());
        let eligible = self.requested.iter().map(|(&workload, requested)| (workload, self.eligible(&alone, requested))).collect::<BTreeMap<_, _>>();
        let ranges = self.requested.iter().flat_map(|(workload, requested)| {
            let fitting = requested.on_machines().map(|(_, machine, Seat { copies, .. })| {
                let declared = domain.range(copies);
                let range = match eligible.get(workload).and_then(|machines| machines.get(machine)) {
                    Some(Ok(range)) => *range,
                    Some(Err(_)) | None if declared.least > 0 => declared,
                    Some(Err(_)) | None => Range::exactly(0),
                };
                (copies, range)
            });
            let (fitting, needed) = (fitting.collect_vec(), requested.demand.seated().least);
            let capacity = fitting.iter().map(|(_, range)| range.most).fold(0, u32::saturating_add);
            fitting.into_iter().map(move |(copies, Range { least, most })| (copies, Range { least: needed.saturating_sub(capacity.saturating_sub(most)).min(most).max(least), most }))
        });
        let (tightened, _) = self.program.narrowed(domain, ranges);
        let refuted = self.program.refuted(&tightened).collect_vec();
        let unplaced = refuted.iter().filter_map(|row| eligible.get(row.counts?));
        let causes = unplaced.flat_map(BTreeMap::values).filter_map(|range| range.as_ref().err()).cloned();
        require_empty(distinct(causes.chain(refuted.iter().map(|row| row.conflict(&tightened))))).map_err(PlanError::Conflicts)?;
        Ok(tightened)
    }

    // --- [SOLUTIONS]

    pub(super) fn fit(&self, limits: &mut SearchLimits) -> Result<Domain, PlanError> { Ok(self.search(&self.tightened()?, [], limits)?.0) }

    pub(super) fn solve(&self, fitting: Option<Domain>, limits: &mut SearchLimits) -> Result<Solution<'held>, PlanError> {
        let tightened = self.tightened()?;
        let costs = self.costs(&tightened);
        let goals = self.objectives.iter().map(Objective::weights).chain([self.cost(&costs)]);
        let (domain, interruption) = match (self.search(&tightened, goals, limits), fitting) {
            (Err(PlanError::Interrupted(reason)), Some(fitting)) => (fitting, Some(reason)),
            (solved, _) => solved?,
        };
        Ok(Solution { domain, costs, interruption })
    }

    fn search(&self, tightened: &Domain, goals: impl IntoIterator<Item = BTreeMap<Variable, i128>>, limits: &mut SearchLimits) -> Result<(Domain, Option<Interruption>), PlanError> {
        let solved = self.program.maximize(tightened, goals, limits).map_err(|error| match error {
            PlanError::Solver(microlp::Error::Infeasible) => NEVec::try_from_vec(self.shortages(tightened, limits)).map_or(error, PlanError::Conflicts),
            error => error,
        })?;
        require_empty(self.conflicts(&solved.0)).map_err(PlanError::Conflicts)?;
        Ok(solved)
    }

    pub(super) fn assignments(&self, domain: &Domain) -> BTreeMap<Address, Assignment> {
        let prepared = self.occupancy.movable().map(|(workload, demand)| {
            let machines = demand.targets.keys().filter(|target| target.try_as_machine_ref().is_some());
            (workload.clone(), machines.map(|machine| (machine.clone(), 0)).collect_vec())
        });
        let staying = self.occupancy.staying().map(|(workload, on)| (workload.clone(), on.clone().0.into_iter().collect_vec()));
        let seated = self.requested.iter().chain(&self.fronts).map(|(&workload, Requested { demand, seats })| {
            let seats = seats.iter().map(|(&target, seat)| (target, domain.range(seat.copies).least as usize));
            let taken = seats.filter(|(target, copies)| *copies > 0 || target.try_as_cluster_ref().is_some());
            (workload.clone(), taken.map(|(target, copies)| (target.clone(), if demand.is_asleep() { 0 } else { copies })).collect_vec())
        });
        grouped(prepared.chain(staying).chain(seated))
    }

    pub(super) fn conflicts(&self, domain: &Domain) -> Vec<PlacementConflict> {
        let (alone, evidence) = (self.alone(), &self.occupancy.evidence);
        let stranded = self.requested.values().filter(|requested| requested.demand.is_asleep()).filter_map(|requested| {
            let refused = self.eligible(&alone, requested).into_iter().map(|(machine, range)| range.err().filter(|_| evidence.limits(machine).is_some()));
            refused.collect::<Option<Vec<_>>>()
        });
        let refuted = self.program.refuted(domain).map(|row| row.conflict(domain));
        distinct(refuted.chain(stranded.flatten()))
    }

    fn shortages(&self, domain: &Domain, limits: &mut SearchLimits) -> Vec<PlacementConflict> {
        let is_open = |requested: &Requested<'_>| requested.seats.values().any(|seat| domain.range(seat.copies).least < domain.range(seat.copies).most);
        let movable = self.requested.iter().filter(|(_, requested)| is_open(requested)).map(|(&workload, _)| workload.clone()).collect();
        let nearest = self.program.least_violated(domain, limits).ok();
        let conflicts = nearest.iter().flat_map(|nearest| self.program.refuted(nearest).map(move |row| row.conflict(nearest)));
        distinct(NEVec::try_from_vec(movable).map(PlacementConflict::Joint).into_iter().chain(conflicts))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn incomparable<'held>(costs: &BTreeMap<&'held ComputeTarget, Option<Cost>>) -> Option<(&'held ComputeTarget, Option<Cost>)> {
    let currency = costs.values().flatten().next().map(|cost| cost.currency);
    costs.iter().find(|(_, cost)| cost.is_none_or(|cost| Some(cost.currency) != currency)).map(|(&machine, &cost)| (machine, cost))
}

const fn name(target: &ComputeTarget) -> &Name {
    match target {
        ComputeTarget::Machine(machine) => machine.name(),
        ComputeTarget::Cluster(cluster) => cluster.name(),
    }
}

fn nanos(cost: Cost) -> i128 { (cost.hourly.round_dp(9) * Decimal::from(1_000_000_000_u64)).to_i128().unwrap_or(i128::MAX) }

pub(super) fn unsuitable(workload: &Address, machine: &Id<{ Kind::Machine }>, reason: UnsuitableReason) -> PlacementConflict {
    PlacementConflict::Unsuitable { workload: workload.clone(), machine: machine.name().clone(), reason }
}

pub(super) fn distinct(conflicts: impl IntoIterator<Item = PlacementConflict>) -> Vec<PlacementConflict> {
    conflicts.into_iter().fold(Vec::new(), |seen, conflict| if seen.contains(&conflict) { seen } else { iter::chain(seen, [conflict]).collect() })
}
