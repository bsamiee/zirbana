use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde::Serialize;
use strum::VariantArray;
use zirbana::errors::{Site, Subject, grouped};
use zirbana::reference::{Address, Id, Kind};
use zirbana_costs::rates::Rate;

use super::SearchLimits;
use super::occupancy::{Holding, Occupancy, Pool, amount, proxy, proxy_bytes};
use super::program::{Domain, Program, Range, Row, Variable, whole};
use super::workloads::{Demand, Prerequisite, Workloads};
use crate::candidates::Assignment;
use crate::errors::{Interruption, PlacementConflict, PlanError, require_empty};
use crate::inventory::{Availability, Quota, Reservation, Resource};
use crate::links::Link;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LIMITS]

#[derive(Debug, Clone)]
pub(super) enum Limit<'held> {
    Stated(PlacementConflict),
    Capacity { machine: &'held Id<{ Kind::Machine }>, resource: Resource },
    Port { machine: &'held Id<{ Kind::Machine }>, port: NonZero<u16> },
    Quota(&'held Quota),
    Connections { database: &'held Address, most: usize },
    Copies(&'held Address),
}

// --- [GOALS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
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
pub(super) struct Solution {
    pub domain: Domain,
    pub fitting: Domain,
    pub interruption: Option<Interruption>,
}

// --- [MODELS]

#[derive(Debug, Clone, Copy)]
pub(super) struct Seat {
    pub copies: Variable,
    pub is_taken: Variable,
}

#[derive(Debug)]
pub(super) struct Model<'held> {
    pub occupancy: &'held Occupancy<'held>,
    pub program: Program<Limit<'held>>,
    pub objectives: Vec<Objective<'held>>,
    pub opened: BTreeMap<&'held Id<{ Kind::Machine }>, Variable>,
    pub pods: BTreeMap<&'held Address, Variable>,
    seats: BTreeMap<&'held Address, BTreeMap<&'held Id<{ Kind::Machine }>, Seat>>,
    sleeping: BTreeMap<&'held Address, BTreeMap<&'held Id<{ Kind::Machine }>, Seat>>,
    fronted: BTreeMap<&'held Id<{ Kind::Machine }>, Variable>,
    prepared: BTreeMap<&'held Id<{ Kind::Machine }>, Variable>,
}

impl<'held> Model<'held> {
    pub(super) fn new(occupancy: &'held Occupancy<'held>) -> Self {
        let mut program = Program::new();
        let Workloads { requested, clustered, .. } = occupancy.workloads;
        let pods = requested.iter().filter_map(|(workload, demand)| Some((workload, demand, clustered.get(workload)?))).map(|(workload, demand, cluster)| {
            let range = match occupancy.evidence.assigned.get(workload) {
                Some(Assignment::Cluster { cluster: recorded, copies }) if recorded == cluster => Range::exactly(whole(*copies)),
                Some(Assignment::Cluster { .. } | Assignment::Machines(_)) => Range::exactly(0),
                None => demand.copies,
            };
            (workload, program.count(range))
        });
        let pods = pods.collect::<BTreeMap<_, _>>();
        let on_machines = requested.iter().filter(|(workload, _)| !clustered.contains_key(*workload));
        let (asleep, awake): (Vec<_>, Vec<_>) = on_machines.partition(|(_, demand)| demand.is_asleep());
        let seats = awake.into_iter().map(|(workload, demand)| {
            let seats = demand.machines.iter().map(|(machine, &range)| {
                let copies = program.count(occupancy.range(workload, demand, (machine, range)));
                (machine, Seat { copies, is_taken: program.any(vec![copies]) })
            });
            (workload, seats.collect::<BTreeMap<_, _>>())
        });
        let seats = seats.collect::<BTreeMap<_, _>>();
        let sleeping = asleep.into_iter().map(|(workload, demand)| {
            let seats = demand.machines.keys().map(|machine| {
                let waking = program.count(Range::up_to(1));
                (machine, Seat { copies: waking, is_taken: waking })
            });
            (workload, seats.collect::<BTreeMap<_, _>>())
        });
        let sleeping = sleeping.collect::<BTreeMap<_, _>>();

        let here = grouped::<_, _, Vec<_>>(seats.values().flatten().map(|(&machine, seat)| (machine, [seat.is_taken])));
        let opened = here.into_iter().map(|(machine, taken)| (machine, program.any(taken))).collect();
        let prepared = occupancy.prepared_fronts();
        let fronts = seats.iter().filter(|(workload, _)| requested.get(**workload).is_some_and(|demand| occupancy.is_front(workload, demand))).flat_map(|(_, seats)| seats);
        let fronts = fronts.filter(|(machine, _)| !prepared.contains(*machine) && !occupancy.is_fronted(machine)).map(|(&machine, seat)| (machine, [seat.is_taken]));
        let fronted = grouped::<_, _, Vec<_>>(fronts).into_iter().map(|(machine, taken)| (machine, program.any(taken))).collect();
        let prepared = prepared.into_iter().map(|machine| (machine, program.count(Range::exactly(1)))).collect();

        let mut model = Self { occupancy, program, objectives: Vec::new(), opened, pods, seats, sleeping, fronted, prepared };
        let ordered = model.ordered();
        let rows = [model.located(), model.suited(), model.reached(), model.fitted(), model.published(), ordered, model.paid(), model.connected(), model.counted()];
        model.program.limit(rows.into_iter().flatten());
        let interchangeable = model.interchangeable();
        model.program.open_in_order(interchangeable);
        model.objectives = model.aims();
        model
    }

    // --- [SEATS]

    fn seating(&self, workload: &Address) -> Option<&BTreeMap<&'held Id<{ Kind::Machine }>, Seat>> { self.seats.get(workload).or_else(|| self.sleeping.get(workload)) }

    fn berths(&self, workload: &Address) -> impl Iterator<Item = (&'held Id<{ Kind::Machine }>, Seat)> { self.seating(workload).into_iter().flatten().map(|(&machine, &seat)| (machine, seat)) }

    pub(super) fn seats(&self, workload: &Address) -> impl Iterator<Item = (&'held Id<{ Kind::Machine }>, Seat)> {
        self.seats.get(workload).into_iter().flatten().map(|(&machine, &seat)| (machine, seat))
    }

    pub(super) fn copies(&self, workload: &Address) -> impl Iterator<Item = Variable> { self.seats(workload).map(|(_, seat)| seat.copies).chain(self.pods.get(workload).copied()) }

    fn claims(&self, workload: &Address) -> impl Iterator<Item = Variable> { self.berths(workload).map(|(_, seat)| seat.copies).chain(self.pods.get(workload).copied()) }

    fn needed(&self, workload: &Address) -> Range {
        let demand = self.occupancy.workloads.requested.get(workload);
        demand.map_or_default(|demand| if self.pods.contains_key(workload) { demand.copies } else { demand.seated() })
    }

    fn hosts(&self, workload: &Address) -> Option<Vec<(Id<{ Kind::Machine }>, Option<Variable>)>> {
        let seated = self.seating(workload).map(|seats| seats.iter().map(|(&machine, seat)| (machine.clone(), Some(seat.is_taken))).collect());
        seated.or_else(|| Some(self.occupancy.place(workload)?.into_iter().map(|machine| (machine, None)).collect()))
    }

    // --- [CONSTRAINTS]

    fn located(&self) -> Vec<Row<Limit<'held>>> {
        let Workloads { requested, others, required, .. } = self.occupancy.workloads;
        let places = required.iter().filter(|workload| !requested.contains_key(*workload)).filter_map(|workload| Some((workload, others.get(workload), self.occupancy.place(workload)?)));
        let misplaced = places.flat_map(|(workload, demand, hosts)| {
            let most = demand.map_or(1, |demand| demand.copies.most.max(1)) as usize;
            let is_single = matches!(workload.kind(), Kind::Instance | Kind::Volume | Kind::Daemon | Kind::Container) && !demand.is_some_and(Demand::is_task);
            let ambiguous = hosts.first().filter(|_| is_single && hosts.len() > most);
            let ambiguous = ambiguous.map(|machine| unsuitable(workload, machine, format!("its location is ambiguous across {}", hosts.iter().map(Id::name).format(", "))));
            let outside = demand.filter(|_| workload.kind() == Kind::Volume).and_then(|demand| hosts.iter().find(|machine| !demand.machines.contains_key(*machine)));
            let reason = "its recorded machine is outside the volume's placement. Include the volume and its consumers to move it";
            let outside = outside.map(|machine| unsuitable(workload, machine, reason.to_owned()));
            ambiguous.into_iter().chain(outside).map(Row::refusal).collect_vec()
        });
        misplaced.collect()
    }

    fn suited(&self) -> Vec<Row<Limit<'held>>> {
        let (occupancy, evidence) = (self.occupancy, self.occupancy.evidence);
        let on_machines = occupancy.workloads.requested.iter().filter(|(workload, _)| !self.pods.contains_key(*workload));
        let rows = on_machines.flat_map(|(workload, demand)| {
            let assigned = evidence.assigned.get(workload).into_iter().flat_map(Assignment::machines).filter(|(machine, _)| evidence.availability(machine) != Availability::Lost);
            let unfit = assigned.filter(|(machine, copies)| demand.machines.get(*machine).is_none_or(|range| copies.get() > range.most as usize));
            let unfit = unfit.map(|(machine, _)| Row::refusal(unsuitable(workload, machine, "its recorded copies conflict with its placement rules".to_owned())));
            let unsuited = self.berths(workload).filter_map(|(machine, seat)| Some((seat, unsuitable(workload, machine, occupancy.unsuitable(workload, demand, machine)?))));
            let unsuited = unsuited.map(|(seat, limit)| Row::new(limit, [(seat.is_taken, 1)], 0));
            let cordoned = self.seats(workload).filter(|(machine, _)| occupancy.is_cordoned(machine));
            let cordoned = cordoned.map(|(machine, seat)| {
                let limit = unsuitable(workload, machine, "it is cordoned, so it keeps the copies it has and takes no other".to_owned());
                Row::new(limit, [(seat.copies, 1)], evidence.copies(workload, machine) as i128)
            });
            let sharing = self.seats(workload).filter(|(machine, _)| occupancy.fleet.is_clustered(machine)).filter_map(|(machine, seat)| Some((machine, seat, demand.scale?.share)));
            let sharing = sharing.map(|(machine, seat, share)| {
                let limit = unsuitable(workload, machine, format!("its cluster leaves room for {share} copies of it there"));
                Row::new(limit, [(seat.copies, 1)], share as i128)
            });
            unfit.chain(unsuited).chain(cordoned).chain(sharing).collect_vec()
        });
        rows.collect()
    }

    fn reached(&self) -> Vec<Row<Limit<'held>>> {
        let Workloads { requested, prerequisites, .. } = self.occupancy.workloads;
        let checked = prerequisites.iter().filter(|Prerequisite { link, is_new }| *is_new || requested.contains_key(&link.from) || requested.contains_key(&link.to));
        checked.flat_map(|prerequisite| self.paths(prerequisite)).collect()
    }

    fn paths(&self, prerequisite: &Prerequisite) -> Vec<Row<Limit<'held>>> {
        let (occupancy, Link { from, to, .. }) = (self.occupancy, &prerequisite.link);
        let requested = &occupancy.workloads.requested;
        let targets = match to.kind() {
            Kind::SharedFilesystem => Some(vec![(to.clone(), None)]),
            _ if requested.get(to).is_some_and(Demand::is_asleep) => None,
            _ => self.hosts(to).map(|hosts| hosts.into_iter().map(|(machine, seat)| (Address::from(&machine), seat)).collect()),
        };
        let Some((sources, targets)) = self.hosts(from).zip(targets) else { return Vec::new() };
        let stopped = (prerequisite.is_entry() && sources.is_empty()).then(|| PlacementConflict::Count { workload: from.clone(), copies: 1, assigned: 0 });
        let is_listening = |machine: &Id<{ Kind::Machine }>, port| occupancy.evidence.machines.get(machine.name()).is_some_and(|limits| limits.is_taken(port, |_| true));
        let is_entrance = |machine: &Id<{ Kind::Machine }>, claim: &Site| prerequisite.is_entry() && Address::from(machine) == *to && claim.subject != Subject::from(to.clone());
        let taken = occupancy.fleet.ports.iter().find(|((machine, port), claim)| is_entrance(machine, claim) && is_listening(machine, *port));
        let taken = taken.map(|((machine, port), claim)| PlacementConflict::Taken { machine: machine.name().clone(), port: *port, claim: claim.clone() });
        let destination = if targets.is_empty() && !requested.contains_key(to) { format!("{to} (not running)") } else { to.to_string() };
        let members = if to.kind() == Kind::Instance { requested.get(to).map_or(targets.len(), |demand| demand.copies.most as usize).max(1) } else { 1 } as i128;
        let rows = sources.into_iter().flat_map(|(machine, source)| {
            let (here, absent) = (Address::from(&machine), i128::from(source.is_none()));
            let taken = taken.clone().map(|taken| Row::new(Limit::Stated(taken), source.map(|source| (source, 1)), -absent));
            let reached = targets.iter().filter(|(target, _)| occupancy.joins(prerequisite, &here, target));
            let (seated, standing): (Vec<_>, Vec<_>) = reached.map(|(_, seat)| *seat).partition(Option::is_some);
            let terms = source.map(|source| (source, members)).into_iter().chain(seated.into_iter().flatten().map(|target| (target, -1)));
            let unreached = PlacementConflict::Unreachable { workload: from.clone(), machine: machine.name().clone(), destination: destination.clone() };
            taken.into_iter().chain([Row::new(Limit::Stated(unreached), terms, standing.len() as i128 - absent * members)]).collect_vec()
        });
        stopped.map(|stopped| Row::refusal(Limit::Stated(stopped))).into_iter().chain(rows).collect()
    }

    fn fitted(&self) -> Vec<Row<Limit<'held>>> {
        let occupancy = self.occupancy;
        let machines = iter::chain(&self.opened, &self.prepared).map(|(&machine, _)| machine).collect::<BTreeSet<_>>();
        let observed = machines.into_iter().filter_map(|machine| Some((machine, occupancy.evidence.machines.get(machine.name())?)));
        let rows = observed.cartesian_product(Resource::VARIANTS).filter_map(|((machine, limits), &resource)| {
            let front = self.front(machine).zip(proxy_bytes(limits, resource).map(i128::from));
            let is_used = *self.prepared.get(machine).filter(|_| front.is_some()).or_else(|| self.opened.get(machine))?;
            let asked = occupancy.starting(machine, resource).filter_map(|holding| Some((self.seats.get(holding.workload)?.get(machine)?.copies, i128::from(amount(holding, limits, resource)))));
            let terms = asked.chain(front).chain([(is_used, -occupancy.room(machine, limits, resource))]);
            Some(Row::new(Limit::Capacity { machine, resource }, terms, 0))
        });
        rows.collect()
    }

    fn front(&self, machine: &Id<{ Kind::Machine }>) -> Option<Variable> { self.prepared.get(machine).or_else(|| self.fronted.get(machine)).copied() }

    fn published(&self) -> Vec<Row<Limit<'held>>> {
        let (occupancy, requested) = (self.occupancy, &self.occupancy.workloads.requested);
        let claims = self.seats.iter().filter_map(|(&workload, seats)| Some((workload, seats, &requested.get(workload)?.ports)));
        let claims = claims.flat_map(|(workload, seats, ports)| seats.iter().cartesian_product(ports).map(move |((&machine, seat), &port)| ((machine, port), [(workload, seat.is_taken)])));
        let rows = grouped::<_, _, Vec<_>>(claims).into_iter().flat_map(|((machine, port), claims)| {
            let is_held = occupancy.fleet.ports.contains_key(&(machine.clone(), port)) || occupancy.holdings(machine).any(|holding| holding.demand.ports.contains(&port));
            let shared = Row::new(Limit::Port { machine, port }, claims.iter().map(|&(_, is_taken)| (is_taken, 1)), 1 - i128::from(is_held));
            let limits = occupancy.evidence.machines.get(machine.name());
            let is_blocked = limits.is_some_and(|limits| limits.is_taken(port, |address| address.is_unspecified() || address == Ipv4Addr::LOCALHOST));
            let blocked = claims.into_iter().filter(move |_| is_blocked).map(move |(workload, is_taken)| {
                let conflict = PlacementConflict::Taken { machine: machine.name().clone(), port, claim: port_of(workload) };
                Row::new(Limit::Stated(conflict), [(is_taken, 1)], 0)
            });
            iter::chain([shared], blocked)
        });
        rows.collect()
    }

    fn ordered(&mut self) -> Vec<Row<Limit<'held>>> {
        let Occupancy { evidence, fleet, .. } = self.occupancy;
        let Self { program, opened, .. } = self;
        let is_optional = |machine: &Id<{ Kind::Machine }>| fleet.pool(machine).is_some() && evidence.availability(machine) == Availability::Unordered;
        let optional = |order: &Address| Id::<{ Kind::Machine }>::try_from(order).ok().filter(is_optional);
        let rows = evidence.quotas.iter().map(|quota| {
            let (members, certain): (Vec<_>, Vec<_>) = quota.orders.iter().partition_map(|(order, &units)| match optional(order) {
                Some(machine) => Either::Left((opened.get(&machine).copied(), i128::from(units))),
                None => Either::Right(i128::from(units)),
            });
            let reserved = quota.reservations.iter().map(|Reservation { orders, available, units }| {
                let (members, certain): (Vec<_>, Vec<_>) = orders.iter().partition_map(|order| match optional(order) {
                    Some(machine) => Either::Left(opened.get(&machine).copied()),
                    None => Either::Right(order),
                });
                let used = (*available).min(certain.len() as u64);
                let left = u32::try_from(available - used).unwrap_or(u32::MAX);
                (program.capped(members.into_iter().flatten().collect(), left), i128::from(*units), i128::from(used))
            });
            let reserved = reserved.collect_vec();
            let required = certain.into_iter().sum::<i128>() - reserved.iter().map(|(_, units, used)| units * used).sum::<i128>();
            let ordering = members.into_iter().filter_map(|(is_opened, units)| Some((is_opened?, units)));
            let terms = ordering.chain(reserved.iter().map(|&(filled, units, _)| (filled, -units)));
            Row::new(Limit::Quota(quota), terms, i128::from(quota.remaining) - required)
        });
        rows.collect()
    }

    fn paid(&self) -> Vec<Row<Limit<'held>>> {
        let Occupancy { evidence, fleet, .. } = self.occupancy;
        let rows = fleet.pools.iter().filter_map(|pool| Some((pool, pool.spend?))).flat_map(|(pool, spend)| {
            let (unpriced, priced): (Vec<_>, Vec<_>) = self.orderable(pool).partition_map(|(machine, is_opened)| {
                let count = evidence.machines.get(machine.name()).and_then(|limits| limits.cost?.count_within(spend));
                count.map_or(Either::Left((machine, is_opened)), |count| Either::Right((is_opened, count)))
            });
            let unpriced = unpriced.into_iter().map(|(machine, is_opened)| {
                let conflict = PlacementConflict::Unpriced { pool: pool.id.clone(), machine: machine.name().clone(), currency: spend.currency().to_string() };
                Row::new(Limit::Stated(conflict), [(is_opened, 1)], 0)
            });
            let allowed = priced.iter().map(|(_, count)| *count).min().unwrap_or(u64::MAX);
            let billed = pool.members.iter().filter(|machine| evidence.availability(machine).is_billed()).count() as u64;
            let spent = PlacementConflict::Spend { pool: pool.id.clone(), members: usize::try_from(allowed).unwrap_or(usize::MAX) };
            let spent = Row::new(Limit::Stated(spent), priced.into_iter().map(|(is_opened, _)| (is_opened, 1)), allowed.saturating_sub(billed).into());
            unpriced.chain([spent]).collect_vec()
        });
        rows.collect()
    }

    fn orderable(&self, pool: &'held Pool) -> impl Iterator<Item = (&'held Id<{ Kind::Machine }>, Variable)> {
        let unordered = pool.members.iter().filter(move |machine| self.occupancy.evidence.availability(machine) == Availability::Unordered);
        unordered.filter_map(move |machine| Some((machine, *self.opened.get(machine)?)))
    }

    fn interchangeable(&self) -> Vec<[Variable; 2]> {
        let Occupancy { evidence, fleet, .. } = self.occupancy;
        let offered = |machine: &Id<{ Kind::Machine }>| self.seats.values().map(|seats| seats.get(machine).map(|seat| self.program.domain().range(seat.copies))).collect_vec();
        let is_alike = |one: &Id<{ Kind::Machine }>, next: &Id<{ Kind::Machine }>| evidence.machines.get(one.name()) == evidence.machines.get(next.name()) && offered(one) == offered(next);
        let pairs = fleet.pools.iter().flat_map(|pool| {
            let members = self.orderable(pool).collect_vec();
            let following = |at: usize, one: &Id<{ Kind::Machine }>| members.iter().skip(at + 1).find(|(next, _)| is_alike(one, next)).map(|&(_, next)| next);
            members.iter().enumerate().filter_map(|(at, &(machine, first))| Some([first, following(at, machine)?])).collect_vec()
        });
        pairs.collect()
    }

    fn connected(&self) -> Vec<Row<Limit<'held>>> {
        let Occupancy { evidence, workloads, .. } = self.occupancy;
        let limits = evidence.connections.iter().filter_map(|(database, &most)| Some((database, workloads.clients.get(database)?, most)));
        let rows = limits.map(|(database, clients, most)| {
            let is_client = |workload: &Address| clients.contains(workload);
            let on_machines = self.occupancy.staying().filter(|(workload, _)| is_client(workload)).flat_map(|(_, hosts)| hosts.values()).sum::<usize>();
            let in_clusters = evidence.clustered.iter().filter(|(workload, _)| !workloads.requested.contains_key(*workload) && is_client(workload));
            let running = on_machines + in_clusters.map(|(_, (_, copies))| copies).sum::<usize>();
            let starting = workloads.requested.keys().filter(|workload| is_client(workload)).flat_map(|workload| self.copies(workload)).map(|copies| (copies, 1));
            Row::new(Limit::Connections { database, most }, starting, (most as i128 - running as i128).max(0))
        });
        rows.collect()
    }

    fn counted(&self) -> Vec<Row<Limit<'held>>> {
        let rows = self.occupancy.workloads.requested.keys().flat_map(|workload| {
            let Range { least, most } = self.needed(workload);
            let total = |weight: i128| self.claims(workload).map(move |copies| (copies, weight));
            [Row::new(Limit::Copies(workload), total(-1), -i128::from(least)).firm(), Row::new(Limit::Copies(workload), total(1), most.into()).firm()]
        });
        rows.collect()
    }

    // --- [OBJECTIVES]

    fn aims(&mut self) -> Vec<Objective<'held>> {
        let (occupancy, Occupancy { evidence, workloads, fleet, .. }) = (self.occupancy, self.occupancy);
        let everything = |variable: Variable, weight: i128| Term { of: BTreeSet::new(), variable, weight };
        let own = |workload: &'held Address, variable: Variable| Term { of: BTreeSet::from([workload]), variable, weight: 1 };

        let ranges = workloads.requested.iter().filter(|(_, demand)| demand.copies.least < demand.copies.most);
        let ranges = ranges.map(|(workload, demand)| (self.copies(workload).collect_vec(), demand.copies.most)).collect_vec();
        let most = Objective { aim: Aim::Demand, terms: ranges.iter().flat_map(|(copies, _)| copies).map(|&copies| everything(copies, 1)).collect() };
        let fairest = (ranges.len() > 1).then(|| self.program.least_part(ranges));
        let fairest = Objective { aim: Aim::Demand, terms: fairest.map(|part| everything(part, 1)).into_iter().collect() };

        let seats = self.seats.iter().flat_map(|(&workload, seats)| seats.iter().map(move |(&machine, &seat)| (workload, machine, seat))).collect_vec();
        let cordoned = seats.iter().filter(|(_, machine, _)| occupancy.is_cordoned(machine));
        let drained = Objective { aim: Aim::Drained, terms: cordoned.map(|(.., seat)| everything(seat.copies, -1)).collect() };
        let kept = fleet.pools.iter().flat_map(|pool| occupancy.kept(pool)).collect::<BTreeSet<_>>();
        let is_extra = |machine: &Id<{ Kind::Machine }>| fleet.pool(machine).is_some() && !kept.contains(machine);
        let closed = [Availability::Unordered, Availability::Retiring, Availability::Ordered, Availability::Active].map(|state| {
            let members = self.opened.iter().filter(|(machine, _)| is_extra(machine) && evidence.availability(machine) == state);
            Objective { aim: Aim::Members, terms: members.map(|(_, &is_opened)| everything(is_opened, -1)).collect() }
        });

        let several = seats.iter().copied().filter(|(workload, ..)| workloads.requested.get(*workload).is_some_and(|demand| demand.copies.most > 1)).collect_vec();
        let lasting = several.iter().copied().filter(|(_, machine, _)| !is_extra(machine)).collect_vec();
        let mut apart = |seats: Vec<(&'held Address, &'held Id<{ Kind::Machine }>, Seat)>| {
            let domains = seats.iter().filter_map(|&(workload, machine, seat)| Some(((workload, evidence.machines.get(machine.name())?.failure_domain.as_ref()?), [seat.is_taken])));
            let domains = grouped::<_, _, Vec<_>>(domains).into_iter().map(|((workload, _), taken)| own(workload, self.program.any(taken))).collect();
            [(Goal::Domains, domains), (Goal::Machines, seats.into_iter().map(|(workload, _, seat)| own(workload, seat.is_taken)).collect())]
        };
        let everywhere = apart(if lasting.len() < several.len() { several } else { Vec::new() });
        let lasting = apart(lasting);
        let running = seats.iter().map(|&(workload, machine, seat)| (workload, seat, whole(evidence.copies(workload, machine)))).filter(|(.., held)| *held > 0);
        let running = running.map(|(workload, seat, held)| own(workload, self.program.capped(vec![seat.copies], held))).collect();
        let callers = workloads.calls.iter().flat_map(|(called, caller)| self.beside([called, caller])).collect();
        let goals = lasting.into_iter().chain([(Goal::Running, running)]).chain(everywhere).chain([(Goal::Callers, callers)]);
        let goals = goals.map(|(goal, terms)| Objective { aim: Aim::Goal(goal), terms });
        [fairest, most, drained].into_iter().chain(closed).chain(goals).filter(|objective| !objective.terms.is_empty()).collect()
    }

    fn beside(&mut self, of @ [called, caller]: [&'held Address; 2]) -> Vec<Term<'held>> {
        let occupancy = self.occupancy;
        let machines = of.into_iter().filter_map(|workload| self.seats.get(workload)).flat_map(BTreeMap::keys).copied().collect::<BTreeSet<_>>();
        let pairs = machines.into_iter().flat_map(|machine| {
            let seat = |workload: &Address| self.seats.get(workload)?.get(machine).map(|seat| seat.is_taken);
            let stands = |workload: &Address| !self.seats.contains_key(workload) && occupancy.place(workload).is_some_and(|machines| machines.contains(machine));
            let from = seat(caller);
            let both = match (seat(called), from) {
                (Some(at), Some(from)) => Some(self.program.both([at, from])),
                (Some(at), None) => stands(caller).then_some(at),
                (None, Some(from)) => stands(called).then_some(from),
                (None, None) => None,
            };
            both.map(|both| (both, 1)).into_iter().chain(from.map(|from| (from, -1)))
        });
        pairs.map(|(variable, weight)| Term { of: BTreeSet::from(of), variable, weight }).collect()
    }

    pub(super) fn rates(&self, domain: &Domain) -> BTreeMap<&'held Id<{ Kind::Machine }>, Option<Rate>> {
        let vacant = self.opened.iter().filter(|(machine, is_opened)| domain.range(**is_opened).most > 0 && self.occupancy.holdings(machine).next().is_none());
        vacant.filter_map(|(&machine, _)| Some((machine, self.occupancy.evidence.machines.get(machine.name())?.cost))).collect()
    }

    fn cost(&self, rates: &BTreeMap<&'held Id<{ Kind::Machine }>, Option<Rate>>) -> BTreeMap<Variable, i128> {
        rates.iter().filter(|_| incomparable(rates).is_none()).filter_map(|(machine, rate)| Some((*self.opened.get(machine)?, -nanos((*rate)?)))).collect()
    }

    // --- [ELIGIBILITY]

    fn alone(&self) -> Domain {
        let domain = self.program.domain();
        let seats = self.seats.values().flat_map(BTreeMap::values);
        self.program.narrowed(domain, seats.map(|seat| (seat.copies, Range { least: 0, ..domain.range(seat.copies) }))).domain
    }

    fn eligible(&self, alone: &Domain, workload: &Address) -> BTreeMap<&'held Id<{ Kind::Machine }>, Result<Range, PlacementConflict>> {
        let most = self.needed(workload).most;
        let ranges = self.berths(workload).map(|(machine, Seat { copies, .. })| {
            let Range { least, most: here } = self.program.domain().range(copies);
            let others = self.berths(workload).filter(|(other, _)| *other != machine).map(|(_, other)| (other.copies, Range::up_to(alone.range(other.copies).most.min(most.saturating_sub(1)))));
            let tried = self.program.narrowed(alone, others.chain([(copies, Range { least: least.max(1), most: here.max(1) })]));
            let refusal = if here == 0 { None } else { tried.refuted().next().map(|row| self.conflict(row, &tried.domain)) };
            (machine, refusal.map_or_else(|| Ok(Range { least, most: self.program.most(&tried.domain, copies).min(here) }), Err))
        });
        ranges.collect()
    }

    fn tightened(&self) -> Result<Domain, PlanError> {
        let (domain, alone) = (self.program.domain(), self.alone());
        let eligible = self.occupancy.workloads.requested.keys().map(|workload| (workload, self.eligible(&alone, workload))).collect::<BTreeMap<_, _>>();
        let ranges = eligible.iter().flat_map(|(workload, machines)| {
            let fitting = self.berths(workload).map(|(machine, Seat { copies, .. })| {
                let declared = domain.range(copies);
                let range = match machines.get(machine) {
                    Some(Ok(range)) => *range,
                    _ if declared.least > 0 => declared,
                    _ => Range::exactly(0),
                };
                (copies, range)
            });
            let (fitting, needed) = (fitting.collect_vec(), self.needed(workload).least);
            let capacity = fitting.iter().map(|(_, range)| range.most).fold(0, u32::saturating_add);
            fitting.into_iter().map(move |(copies, Range { least, most })| (copies, Range { least: needed.saturating_sub(capacity.saturating_sub(most)).min(most).max(least), most }))
        });
        let tightened = self.program.narrowed(domain, ranges).domain;
        let refuted = self.program.refuted(&tightened).collect_vec();
        let unplaced = refuted.iter().filter_map(|row| if let Limit::Copies(workload) = &row.limit { eligible.get(workload) } else { None });
        let causes = unplaced.flat_map(BTreeMap::values).filter_map(|range| range.as_ref().err()).cloned();
        require_empty(distinct(causes.chain(refuted.iter().map(|row| self.conflict(row, &tightened))))).map_err(PlanError::Conflicts)?;
        Ok(tightened)
    }

    // --- [SOLUTIONS]

    pub(super) fn solve(&self, is_optimal: bool, limits: &mut SearchLimits) -> Result<Solution, PlanError> {
        let fitting = self.tightened()?;
        let rates = self.rates(&fitting);
        let goals = self.objectives.iter().map(Objective::weights).chain([self.cost(&rates)]).filter(|_| is_optimal);
        let (domain, interruption) = self.program.maximize(&fitting, goals, limits).map_err(|error| match error {
            PlanError::Solver(microlp::Error::Infeasible) => NEVec::try_from_vec(self.shortages(&fitting, limits)).map_or(error, PlanError::Conflicts),
            error => error,
        })?;
        self.admit(&domain)?;
        Ok(Solution { domain, fitting, interruption })
    }

    pub(super) fn assignments(&self, domain: &Domain) -> BTreeMap<Address, Assignment> {
        let Occupancy { workloads, evidence, .. } = self.occupancy;
        let count = |copies: Variable| domain.range(copies).least as usize;
        let prepared = self.occupancy.movable().map(|(workload, demand)| (workload.clone(), demand.machines.keys().map(|machine| (machine.clone(), 0)).collect::<BTreeMap<_, _>>()));
        let staying = self.occupancy.staying().map(|(workload, hosts)| (workload.clone(), hosts.clone()));
        let seated = workloads.requested.iter().filter(|(workload, _)| !self.pods.contains_key(*workload)).map(|(workload, demand)| {
            let seats = self.berths(workload).map(|(machine, seat)| (machine.clone(), count(seat.copies))).filter(|(_, copies)| *copies > 0);
            (workload.clone(), seats.map(|(machine, copies)| (machine, if demand.is_asleep() { 0 } else { copies })).collect())
        });
        let on_machines = grouped::<_, _, BTreeMap<_, _>>(prepared.chain(staying).chain(seated)).into_iter().map(|(workload, hosts)| (workload, Assignment::Machines(hosts)));
        let in_clusters = workloads.clustered.iter().map(|(workload, cluster)| {
            let recorded = evidence.clustered.get(workload).map_or(0, |(_, copies)| *copies);
            (workload.clone(), Assignment::Cluster { cluster: cluster.clone(), copies: self.pods.get(workload).map_or(recorded, |&pods| count(pods)) })
        });
        on_machines.chain(in_clusters).collect()
    }

    pub(super) fn admit(&self, domain: &Domain) -> Result<(), PlanError> {
        let (alone, evidence) = (self.alone(), self.occupancy.evidence);
        let stranded = self.sleeping.keys().filter_map(|workload| {
            let refused = self.eligible(&alone, workload).into_iter().map(|(machine, range)| range.err().filter(|_| evidence.machines.contains_key(machine.name())));
            refused.collect::<Option<Vec<_>>>()
        });
        let refuted = self.program.refuted(domain).map(|row| self.conflict(row, domain));
        require_empty(distinct(refuted.chain(stranded.flatten()))).map_err(PlanError::Conflicts)
    }

    fn shortages(&self, domain: &Domain, limits: &mut SearchLimits) -> Vec<PlacementConflict> {
        let is_open = |workload: &Address| self.claims(workload).any(|copies| domain.range(copies).least < domain.range(copies).most);
        let movable = self.occupancy.workloads.requested.keys().filter(|workload| is_open(workload)).cloned().collect();
        let nearest = self.program.least_violated(domain, limits).ok();
        let conflicts = nearest.iter().flat_map(|nearest| self.program.refuted(nearest).map(move |row| self.conflict(row, nearest)));
        distinct(NEVec::try_from_vec(movable).map(PlacementConflict::Joint).into_iter().chain(conflicts))
    }

    // --- [CONFLICTS]

    pub(super) fn conflict(&self, row: &Row<Limit<'held>>, domain: &Domain) -> PlacementConflict {
        let (occupancy, excess) = (self.occupancy, row.excess(domain));
        let copies = |workload: &Address, machine: &Id<{ Kind::Machine }>| self.seats.get(workload).and_then(|seats| seats.get(machine)).map_or(0, |seat| domain.range(seat.copies).least);
        match &row.limit {
            Limit::Stated(conflict) => conflict.clone(),
            Limit::Capacity { machine, resource } => {
                let limits = occupancy.evidence.machines.get(machine.name()).cloned().unwrap_or_default();
                let asked = occupancy.starting(machine, *resource);
                let asked = asked.map(|holding| (holding.workload.clone(), amount(holding, &limits, *resource).saturating_mul(copies(holding.workload, machine).into())));
                let front = self.front(machine).filter(|&front| domain.range(front).least > 0).and_then(|_| proxy_bytes(&limits, *resource));
                let held = [occupancy.held(machine, &limits, *resource), occupancy.busy(machine, &limits, *resource)];
                PlacementConflict::Capacity {
                    machine: machine.name().clone(),
                    resource: *resource,
                    needed: asked.chain(front.map(|bytes| (proxy(machine), bytes))).filter(|(_, amount)| *amount > 0).collect(),
                    held: held.into_iter().flatten().collect(),
                    observed: limits.capacity(*resource),
                    others: Some(limits.occupied_bytes()).filter(|bytes| *resource == Resource::Memory && *bytes > 0),
                }
            }
            Limit::Port { machine, port } => {
                let starting = occupancy.requested(machine).filter(|holding| copies(holding.workload, machine) > 0);
                let claims = starting.chain(occupancy.holdings(machine)).filter(|Holding { demand, .. }| demand.ports.contains(port)).map(|holding| port_of(holding.workload));
                let claims = claims.chain(occupancy.fleet.ports.get(&((*machine).clone(), *port)).cloned()).collect();
                PlacementConflict::Port { machine: machine.name().clone(), port: *port, claims }
            }
            Limit::Quota(Quota { scope, name, remaining, .. }) =>
                PlacementConflict::Quota { scope: scope.clone(), name: name.clone(), required: remaining.saturating_add(excess), remaining: *remaining },
            Limit::Connections { database, most } => {
                let copies = most.saturating_add(usize::try_from(excess).unwrap_or(usize::MAX));
                PlacementConflict::Connections { database: (*database).clone(), copies, most: *most }
            }
            Limit::Copies(workload) => {
                let assigned = self.claims(workload).map(|copies| domain.range(copies).most as usize).sum();
                PlacementConflict::Count { workload: (*workload).clone(), copies: self.needed(workload).least as usize, assigned }
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn incomparable<'held>(rates: &BTreeMap<&'held Id<{ Kind::Machine }>, Option<Rate>>) -> Option<(&'held Id<{ Kind::Machine }>, Option<Rate>)> {
    let currency = rates.values().flatten().next().map(|rate| rate.currency());
    rates.iter().find(|(_, rate)| rate.is_none_or(|rate| Some(rate.currency()) != currency)).map(|(&machine, &rate)| (machine, rate))
}

fn nanos(rate: Rate) -> i128 { (rate.hourly() * Decimal::from(1_000_000_000_u64)).to_i128().unwrap_or(i128::MAX) }

fn distinct(conflicts: impl IntoIterator<Item = PlacementConflict>) -> Vec<PlacementConflict> {
    conflicts.into_iter().fold(Vec::new(), |seen, conflict| if seen.contains(&conflict) { seen } else { iter::chain(seen, [conflict]).collect() })
}

fn unsuitable(workload: &Address, machine: &Id<{ Kind::Machine }>, reason: String) -> Limit<'static> {
    Limit::Stated(PlacementConflict::Unsuitable { workload: workload.clone(), machine: machine.name().clone(), reason })
}

fn port_of(workload: &Address) -> Site { Site::from(workload.clone()).key("port") }
