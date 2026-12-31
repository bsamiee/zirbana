use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use zirbana::errors::{Site, Subject, grouped};
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_costs::rates::Rate;

use super::SearchLimits;
use super::occupancy::{Holding, Occupancy, Pool, amount, proxy};
use super::program::{Domain, Program, Range, Row, Variable, whole};
use super::workloads::{Demand, Load, Prerequisite, Workloads};
use crate::candidates::Assignment;
use crate::errors::{Interruption, PlacementConflict, PlanError, require_empty};
use crate::inventory::{Availability, Limits, Quota, Reservation, Resource};
use crate::links::Link;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LIMITS]

#[derive(Debug, Clone)]
pub(super) enum Limit<'held> {
    Stated(PlacementConflict),
    Capacity { machine: &'held ComputeTarget, resource: Resource },
    Port { machine: &'held ComputeTarget, port: NonZero<u16> },
    Quota(&'held Quota),
    Connections { database: &'held Address, most: usize },
    Copies(&'held Address),
}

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
    pub rates: BTreeMap<&'held ComputeTarget, Option<Rate>>,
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
    pub occupancy: &'held Occupancy,
    pub program: Program<Limit<'held>>,
    pub objectives: Vec<Objective<'held>>,
    pub opened: BTreeMap<&'held ComputeTarget, Variable>,
    seats: BTreeMap<&'held Address, BTreeMap<&'held ComputeTarget, Seat>>,
    sleeping: BTreeMap<&'held Address, BTreeMap<&'held ComputeTarget, Seat>>,
    fronts: BTreeMap<&'held ComputeTarget, Variable>,
}

impl<'held> Model<'held> {
    pub(super) fn new(occupancy: &'held Occupancy) -> Self {
        let mut program = Program::new();
        let requested = &occupancy.workloads.requested;
        let (asleep, awake): (Vec<_>, Vec<_>) = requested.iter().partition(|(_, demand)| demand.is_asleep());
        let [seats, sleeping] = [awake, asleep].map(|workloads| {
            let seated = workloads.into_iter().map(|(workload, demand)| {
                let seats = demand.targets.iter().map(|(target, &range)| {
                    let copies = program.count(occupancy.range(workload, demand, target, range));
                    (target, Seat { copies, is_taken: program.any(vec![copies]) })
                });
                (workload, seats.collect::<BTreeMap<_, _>>())
            });
            seated.collect::<BTreeMap<_, _>>()
        });

        let here = grouped::<_, _, Vec<_>>(seats.values().flatten().filter(|(target, _)| target.try_as_machine_ref().is_some()).map(|(&machine, seat)| (machine, [seat.is_taken])));
        let opened = here.into_iter().map(|(machine, taken)| (machine, program.any(taken))).collect::<BTreeMap<_, _>>();
        let prepared = occupancy.prepared_fronts();
        let fronted = seats.iter().filter(|(workload, _)| requested.get(**workload).is_some_and(|demand| demand.is_proxied)).flat_map(|(_, seats)| seats);
        let fronted = fronted.filter(|(machine, _)| opened.contains_key(*machine) && !prepared.contains(*machine) && !occupancy.is_fronted(machine)).map(|(&machine, seat)| (machine, [seat.is_taken]));
        let mut fronts = grouped::<_, _, Vec<_>>(fronted).into_iter().map(|(machine, taken)| (machine, program.any(taken))).collect::<BTreeMap<_, _>>();
        fronts.extend(prepared.into_iter().map(|machine| (machine, program.count(Range::exactly(1)))));

        let mut model = Self { occupancy, program, objectives: Vec::new(), opened, seats, sleeping, fronts };
        let ordered = model.ordered();
        let rows = [model.located(), model.suited(), model.reached(), model.fitted(), model.published(), ordered, model.paid(), model.connected(), model.counted()];
        model.program.limit(rows.into_iter().flatten());
        let interchangeable = model.interchangeable();
        model.program.open_in_order(interchangeable);
        model.objectives = model.aims();
        model
    }

    // --- [SEATS]

    fn seating(&self, workload: &Address) -> Option<&BTreeMap<&'held ComputeTarget, Seat>> { self.seats.get(workload).or_else(|| self.sleeping.get(workload)) }

    fn claims(&self, workload: &Address) -> impl Iterator<Item = Variable> { self.seating(workload).into_iter().flat_map(BTreeMap::values).map(|seat| seat.copies) }

    fn berths(&self, workload: &Address) -> impl Iterator<Item = (&'held Id<{ Kind::Machine }>, &'held ComputeTarget, Seat)> {
        self.seating(workload).into_iter().flatten().filter_map(|(&target, &seat)| Some((target.try_as_machine_ref()?, target, seat)))
    }

    pub(super) fn seats(&self, workload: &Address) -> impl Iterator<Item = (&'held ComputeTarget, Seat)> { self.seats.get(workload).into_iter().flatten().map(|(&target, &seat)| (target, seat)) }

    fn needed(&self, workload: &Address) -> Range { self.occupancy.workloads.requested.get(workload).map_or_default(Demand::seated) }

    fn hosts(&self, workload: &Address, seats: Option<&BTreeMap<&'held ComputeTarget, Seat>>) -> Option<Vec<(Id<{ Kind::Machine }>, Option<Variable>)>> {
        let seated = seats.map(|seats| seats.iter().map(|(&target, seat)| (target.clone(), Some(seat.is_taken))).collect_vec());
        let places = seated.or_else(|| Some(self.occupancy.place(workload)?.0.into_keys().map(|target| (target, None)).collect()))?;
        let hosts = places.iter().map(|(target, seat)| Some(self.occupancy.fleet.hosts(target)?.into_iter().map(|machine| (machine.clone(), *seat)).collect_vec()));
        hosts.collect::<Option<Vec<_>>>().map(|hosts| hosts.concat())
    }

    // --- [CONSTRAINTS]

    fn located(&self) -> Vec<Row<Limit<'held>>> {
        let Workloads { requested, others, required, .. } = &self.occupancy.workloads;
        let places = required.iter().filter(|workload| !requested.contains_key(*workload)).filter_map(|workload| Some((workload, others.get(workload), self.occupancy.place(workload)?)));
        let misplaced = places.flat_map(|(workload, demand, on)| {
            let hosts = on.machines().collect_vec();
            let most = demand.map_or(1, |demand| demand.copies.most.max(1)) as usize;
            let is_single = matches!(workload.kind(), Kind::Instance | Kind::Volume | Kind::Daemon | Kind::Container) && !demand.is_some_and(Demand::is_task);
            let ambiguous = hosts.first().filter(|_| is_single && hosts.len() > most);
            let ambiguous = ambiguous.map(|machine| unsuitable(workload, machine, format!("its location is ambiguous across {}", hosts.iter().map(|machine| machine.name()).format(", "))));
            let outside =
                demand.filter(|_| workload.kind() == Kind::Volume).and_then(|demand| hosts.iter().find(|machine| !demand.targets.keys().any(|target| target.try_as_machine_ref() == Some(**machine))));
            let reason = "its recorded machine is outside the volume's placement. Include the volume and its consumers to move it";
            let outside = outside.map(|machine| unsuitable(workload, machine, reason.to_owned()));
            ambiguous.into_iter().chain(outside).map(Row::refusal).collect_vec()
        });
        misplaced.collect()
    }

    fn suited(&self) -> Vec<Row<Limit<'held>>> {
        let (occupancy, evidence) = (self.occupancy, &self.occupancy.evidence);
        let on_machines = occupancy.workloads.requested.iter().filter(|(workload, _)| !occupancy.is_clustered(workload));
        let rows = on_machines.flat_map(|(workload, demand)| {
            let assigned = evidence.assigned.get(workload).into_iter().flat_map(Assignment::running).filter(|(target, _)| evidence.availability(target) != Availability::Lost);
            let unfit = assigned.filter(|(target, copies)| demand.targets.get(*target).is_none_or(|range| copies.get() > range.most as usize));
            let unfit = unfit.filter_map(|(target, _)| Some(Row::refusal(unsuitable(workload, target.try_as_machine_ref()?, "its recorded copies conflict with its placement rules".to_owned()))));
            let unsuited = self.berths(workload).filter_map(|(machine, _, seat)| Some((seat, unsuitable(workload, machine, occupancy.unsuitable(workload, demand, machine.name())?))));
            let unsuited = unsuited.map(|(seat, limit)| Row::new(limit, [(seat.is_taken, 1)], 0));
            let awake = || self.berths(workload).filter(|_| !demand.is_asleep());
            let cordoned = awake().filter(|(_, target, _)| occupancy.is_cordoned(target)).map(|(machine, target, seat)| {
                let limit = unsuitable(workload, machine, "it is cordoned, so it keeps the copies it has and takes no other".to_owned());
                Row::new(limit, [(seat.copies, 1)], evidence.copies(workload, target) as i128)
            });
            let sharing = awake().filter(|(_, target, _)| occupancy.fleet.is_member(target)).filter_map(|(machine, _, seat)| Some((machine, seat, demand.scale?.share)));
            let sharing = sharing.map(|(machine, seat, share)| {
                let limit = unsuitable(workload, machine, format!("its cluster leaves room for {share} copies of it there"));
                Row::new(limit, [(seat.copies, 1)], share as i128)
            });
            unfit.chain(unsuited).chain(cordoned).chain(sharing).collect_vec()
        });
        rows.collect()
    }

    fn reached(&self) -> Vec<Row<Limit<'held>>> {
        let Workloads { requested, prerequisites, .. } = &self.occupancy.workloads;
        let checked = prerequisites.iter().filter(|Prerequisite { link, is_new }| *is_new || requested.contains_key(&link.from) || requested.contains_key(&link.to));
        checked.flat_map(|prerequisite| self.paths(prerequisite)).collect()
    }

    fn paths(&self, prerequisite: &Prerequisite) -> Vec<Row<Limit<'held>>> {
        let (occupancy, Link { from, to, .. }) = (self.occupancy, &prerequisite.link);
        let requested = &occupancy.workloads.requested;
        let targets = match to.kind() {
            Kind::SharedFilesystem => Some(vec![(to.clone(), None)]),
            _ if requested.get(to).is_some_and(Demand::is_asleep) => None,
            _ => self.hosts(to, self.seating(to)).map(|hosts| hosts.into_iter().map(|(machine, seat)| (Address::from(&machine), seat)).collect()),
        };
        let Some((sources, targets)) = self.hosts(from, self.seating(from)).zip(targets) else { return Vec::new() };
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
        let machines = iter::chain(self.opened.keys(), self.fronts.keys()).copied().collect::<BTreeSet<_>>();
        let observed = machines.into_iter().filter_map(|machine| Some((machine, occupancy.evidence.limits(machine)?)));
        let rows = observed.cartesian_product(Resource::VARIANTS).filter_map(|((machine, limits), &resource)| {
            let front = self.front(machine, limits, resource).map(|(front, amount)| (front, amount.into()));
            let is_used = front.map(|(front, _)| front).filter(|&front| self.program.domain().range(front).least > 0).or_else(|| self.opened.get(machine).copied())?;
            let asked = occupancy.starting(machine, resource).filter_map(|holding| Some((self.seats.get(holding.workload)?.get(machine)?.copies, i128::from(amount(holding, limits, resource)))));
            let terms = asked.chain(front).chain([(is_used, -occupancy.room(machine, limits, resource))]);
            Some(Row::new(Limit::Capacity { machine, resource }, terms, 0))
        });
        rows.collect()
    }

    fn front(&self, machine: &ComputeTarget, limits: &Limits, resource: Resource) -> Option<(Variable, u64)> {
        let amount = limits.capacity(resource).map(|_| Demand::proxy().reserved.amount(resource)).filter(|amount| *amount > 0);
        self.fronts.get(machine).copied().zip(amount)
    }

    fn published(&self) -> Vec<Row<Limit<'held>>> {
        let (occupancy, requested) = (self.occupancy, &self.occupancy.workloads.requested);
        let claims = self.seats.iter().filter_map(|(&workload, seats)| Some((workload, seats, &requested.get(workload)?.ports)));
        let claims = claims.flat_map(|(workload, seats, ports)| seats.iter().cartesian_product(ports).map(move |((&machine, seat), &port)| ((machine, port), [(workload, seat.is_taken)])));
        let rows = grouped::<_, _, Vec<_>>(claims).into_iter().flat_map(|((machine, port), claims)| {
            let is_held = occupancy.fleet.claim(machine, port).is_some() || occupancy.holdings(machine).any(|holding| holding.demand.ports.contains(&port));
            let shared = Row::new(Limit::Port { machine, port }, claims.iter().map(|&(_, is_taken)| (is_taken, 1)), 1 - i128::from(is_held));
            let limits = occupancy.evidence.limits(machine);
            let is_blocked = limits.is_some_and(|limits| limits.is_taken(port, |address| address.is_unspecified() || address == Ipv4Addr::LOCALHOST));
            let blocked = claims.into_iter().filter(move |_| is_blocked).map(move |(workload, is_taken)| {
                let conflict = PlacementConflict::Taken { machine: name(machine).clone(), port, claim: port_of(workload) };
                Row::new(Limit::Stated(conflict), [(is_taken, 1)], 0)
            });
            iter::chain([shared], blocked)
        });
        rows.collect()
    }

    fn ordered(&mut self) -> Vec<Row<Limit<'held>>> {
        let Occupancy { evidence, fleet, .. } = self.occupancy;
        let Self { program, opened, .. } = self;
        let is_optional = |target: &ComputeTarget| fleet.pool(target).is_some() && evidence.availability(target) == Availability::Unordered;
        let optional = |order: &Address| ComputeTarget::try_from(order).ok().filter(is_optional);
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
                let count = evidence.limits(machine).and_then(|limits| limits.cost?.count_within(spend));
                count.map_or(Either::Left((machine, is_opened)), |count| Either::Right((is_opened, count)))
            });
            let unpriced = unpriced.into_iter().map(|(machine, is_opened)| {
                let conflict = PlacementConflict::Unpriced { pool: pool.id.clone(), machine: name(machine).clone(), currency: spend.currency().to_string() };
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

    fn orderable(&self, pool: &'held Pool) -> impl Iterator<Item = (&'held ComputeTarget, Variable)> {
        let unordered = pool.members.iter().filter(move |machine| self.occupancy.evidence.availability(machine) == Availability::Unordered);
        unordered.filter_map(move |machine| Some((machine, *self.opened.get(machine)?)))
    }

    fn interchangeable(&self) -> Vec<[Variable; 2]> {
        let Occupancy { evidence, fleet, .. } = self.occupancy;
        let offered = |machine: &ComputeTarget| self.seats.values().map(|seats| seats.get(machine).map(|seat| self.program.domain().range(seat.copies))).collect_vec();
        let is_alike = |one: &ComputeTarget, next: &ComputeTarget| evidence.limits(one) == evidence.limits(next) && offered(one) == offered(next);
        let pairs = fleet.pools.iter().flat_map(|pool| {
            let members = self.orderable(pool).collect_vec();
            let following = |at: usize, one: &ComputeTarget| members.iter().skip(at + 1).find(|(next, _)| is_alike(one, next)).map(|&(_, next)| next);
            members.iter().enumerate().filter_map(|(at, &(machine, first))| Some([first, following(at, machine)?])).collect_vec()
        });
        pairs.collect()
    }

    fn connected(&self) -> Vec<Row<Limit<'held>>> {
        let Occupancy { evidence, workloads, .. } = self.occupancy;
        let limits = evidence.connections.iter().filter_map(|(database, &most)| Some((database, workloads.clients.get(database)?, most)));
        let rows = limits.map(|(database, clients, most)| {
            let is_client = |workload: &Address| clients.contains(workload);
            let running = self.occupancy.staying().filter(|(workload, _)| is_client(workload)).map(|(_, on)| on.copies()).sum::<usize>();
            let starting = workloads.requested.keys().filter(|workload| is_client(workload)).flat_map(|workload| self.seats(workload)).map(|(_, seat)| (seat.copies, 1));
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
        let ranges = ranges.map(|(workload, demand)| (self.claims(workload).collect_vec(), demand.copies.most)).collect_vec();
        let most = Objective { aim: Aim::Demand, terms: ranges.iter().flat_map(|(copies, _)| copies).map(|&copies| everything(copies, 1)).collect() };
        let fairest = (ranges.len() > 1).then(|| self.program.least_part(ranges));
        let fairest = Objective { aim: Aim::Demand, terms: fairest.map(|part| everything(part, 1)).into_iter().collect() };

        let seats = self.seats.iter().flat_map(|(&workload, seats)| seats.iter().map(move |(&machine, &seat)| (workload, machine, seat)));
        let seats = seats.filter(|(_, machine, _)| self.opened.contains_key(machine)).collect_vec();
        let cordoned = seats.iter().filter(|(_, machine, _)| occupancy.is_cordoned(machine));
        let drained = Objective { aim: Aim::Drained, terms: cordoned.map(|(.., seat)| everything(seat.copies, -1)).collect() };
        let kept = fleet.pools.iter().flat_map(|pool| occupancy.kept(pool)).collect::<BTreeSet<_>>();
        let is_extra = |machine: &ComputeTarget| fleet.pool(machine).is_some() && !kept.contains(machine);
        let closed = [Availability::Unordered, Availability::Retiring, Availability::Ordered, Availability::Active].map(|state| {
            let members = self.opened.iter().filter(|(machine, _)| is_extra(machine) && evidence.availability(machine) == state);
            Objective { aim: Aim::Members, terms: members.map(|(_, &is_opened)| everything(is_opened, -1)).collect() }
        });

        let several = seats.iter().copied().filter(|(workload, ..)| workloads.requested.get(*workload).is_some_and(|demand| demand.copies.most > 1)).collect_vec();
        let lasting = several.iter().copied().filter(|(_, machine, _)| !is_extra(machine)).collect_vec();
        let mut apart = |seats: Vec<(&'held Address, &'held ComputeTarget, Seat)>| {
            let domains = seats.iter().filter_map(|&(workload, machine, seat)| Some(((workload, evidence.limits(machine)?.failure_domain.as_ref()?), [seat.is_taken])));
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
        let [at, from] = [called, caller].map(|workload| self.hosts(workload, self.seats.get(workload)).unwrap_or_default().into_iter().collect::<BTreeMap<_, _>>());
        let joined = at.into_iter().filter_map(|(host, at)| match (at, *from.get(&host)?) {
            (Some(at), Some(from)) => Some(self.program.both([at, from])),
            (seat, None) | (None, seat) => seat,
        });
        let joined = joined.collect_vec();
        let leaving = self.seats.get(caller).into_iter().flat_map(BTreeMap::values).map(|seat| (seat.is_taken, -1));
        joined.into_iter().map(|both| (both, 1)).chain(leaving).map(|(variable, weight)| Term { of: BTreeSet::from(of), variable, weight }).collect()
    }

    pub(super) fn rates(&self, domain: &Domain) -> BTreeMap<&'held ComputeTarget, Option<Rate>> {
        let is_vacant = |machine: &ComputeTarget| self.occupancy.holdings(machine).all(|holding| holding.demand.load == Load::Proxy);
        let vacant = self.opened.iter().filter(|(machine, is_opened)| domain.range(**is_opened).most > 0 && is_vacant(machine));
        vacant.filter_map(|(&machine, _)| Some((machine, self.occupancy.evidence.limits(machine)?.cost))).collect()
    }

    fn cost(&self, rates: &BTreeMap<&'held ComputeTarget, Option<Rate>>) -> BTreeMap<Variable, i128> {
        rates.iter().filter(|_| incomparable(rates).is_none()).filter_map(|(machine, rate)| Some((*self.opened.get(machine)?, -nanos((*rate)?)))).collect()
    }

    // --- [ELIGIBILITY]

    fn alone(&self) -> Domain {
        let domain = self.program.domain();
        let seats = self.seats.values().flatten().filter(|(target, _)| self.opened.contains_key(*target));
        self.program.narrowed(domain, seats.map(|(_, seat)| (seat.copies, Range { least: 0, ..domain.range(seat.copies) }))).0
    }

    fn eligible(&self, alone: &Domain, workload: &Address) -> BTreeMap<&'held ComputeTarget, Result<Range, PlacementConflict>> {
        let most = self.needed(workload).most;
        let ranges = self.berths(workload).map(|(_, machine, Seat { copies, .. })| {
            let Range { least, most: here } = self.program.domain().range(copies);
            let others = self.berths(workload).filter(|(_, other, _)| *other != machine).map(|(.., other)| (other.copies, Range::up_to(alone.range(other.copies).most.min(most.saturating_sub(1)))));
            let (tried, refuted) = self.program.narrowed(alone, others.chain([(copies, Range { least: least.max(1), most: here.max(1) })]));
            let refusal = refuted.filter(|_| here > 0).map(|row| self.conflict(row, &tried));
            (machine, refusal.map_or_else(|| Ok(Range { least, most: self.program.most(&tried, copies).min(here) }), Err))
        });
        ranges.collect()
    }

    fn tightened(&self) -> Result<Domain, PlanError> {
        let (domain, alone) = (self.program.domain(), self.alone());
        let eligible = self.occupancy.workloads.requested.keys().map(|workload| (workload, self.eligible(&alone, workload))).collect::<BTreeMap<_, _>>();
        let ranges = eligible.iter().flat_map(|(workload, machines)| {
            let fitting = self.berths(workload).map(|(_, machine, Seat { copies, .. })| {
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
        let (tightened, _) = self.program.narrowed(domain, ranges);
        let refuted = self.program.refuted(&tightened).collect_vec();
        let unplaced = refuted.iter().filter_map(|row| if let Limit::Copies(workload) = &row.limit { eligible.get(workload) } else { None });
        let causes = unplaced.flat_map(BTreeMap::values).filter_map(|range| range.as_ref().err()).cloned();
        require_empty(distinct(causes.chain(refuted.iter().map(|row| self.conflict(row, &tightened))))).map_err(PlanError::Conflicts)?;
        Ok(tightened)
    }

    // --- [SOLUTIONS]

    pub(super) fn fit(&self, limits: &mut SearchLimits) -> Result<Domain, PlanError> { Ok(self.search(&self.tightened()?, [], limits)?.0) }

    pub(super) fn solve(&self, fitting: Option<Domain>, limits: &mut SearchLimits) -> Result<Solution<'held>, PlanError> {
        let tightened = self.tightened()?;
        let rates = self.rates(&tightened);
        let goals = self.objectives.iter().map(Objective::weights).chain([self.cost(&rates)]);
        let (domain, interruption) = match (self.search(&tightened, goals, limits), fitting) {
            (Err(PlanError::Interrupted(reason)), Some(fitting)) => (fitting, Some(reason)),
            (solved, _) => solved?,
        };
        Ok(Solution { domain, rates, interruption })
    }

    fn search(&self, tightened: &Domain, goals: impl IntoIterator<Item = BTreeMap<Variable, i128>>, limits: &mut SearchLimits) -> Result<(Domain, Option<Interruption>), PlanError> {
        let solved = self.program.maximize(tightened, goals, limits).map_err(|error| match error {
            PlanError::Solver(microlp::Error::Infeasible) => NEVec::try_from_vec(self.shortages(tightened, limits)).map_or(error, PlanError::Conflicts),
            error => error,
        })?;
        self.admit(&solved.0)?;
        Ok(solved)
    }

    pub(super) fn assignments(&self, domain: &Domain) -> BTreeMap<Address, Assignment> {
        let prepared = self.occupancy.movable().map(|(workload, demand)| {
            let machines = demand.targets.keys().filter(|target| target.try_as_machine_ref().is_some());
            (workload.clone(), machines.map(|machine| (machine.clone(), 0)).collect_vec())
        });
        let staying = self.occupancy.staying().map(|(workload, on)| (workload.clone(), on.clone().0.into_iter().collect_vec()));
        let seated = self.occupancy.workloads.requested.iter().map(|(workload, demand)| {
            let seats = self.seating(workload).into_iter().flatten().map(|(&target, seat)| (target, domain.range(seat.copies).least as usize));
            let taken = seats.filter(|(target, copies)| *copies > 0 || target.try_as_cluster_ref().is_some());
            (workload.clone(), taken.map(|(target, copies)| (target.clone(), if demand.is_asleep() { 0 } else { copies })).collect_vec())
        });
        let fronted = self.fronts.iter().filter(|(_, front)| domain.range(**front).least > 0).filter_map(|(target, _)| Some((proxy(target.try_as_machine_ref()?), vec![((*target).clone(), 1)])));
        grouped(prepared.chain(staying).chain(seated).chain(fronted))
    }

    pub(super) fn admit(&self, domain: &Domain) -> Result<(), PlanError> {
        let (alone, evidence) = (self.alone(), &self.occupancy.evidence);
        let stranded = self.sleeping.keys().filter_map(|workload| {
            let refused = self.eligible(&alone, workload).into_iter().map(|(machine, range)| range.err().filter(|_| evidence.limits(machine).is_some()));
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
        let copies = |workload: &Address, machine: &ComputeTarget| self.seats.get(workload).and_then(|seats| seats.get(machine)).map_or(0, |seat| domain.range(seat.copies).least);
        match &row.limit {
            Limit::Stated(conflict) => conflict.clone(),
            Limit::Capacity { machine, resource } => {
                let limits = occupancy.evidence.limits(machine).cloned().unwrap_or_default();
                let asked = occupancy.starting(machine, *resource);
                let asked = asked.map(|holding| (holding.workload.clone(), amount(holding, &limits, *resource).saturating_mul(copies(holding.workload, machine).into())));
                let front = self.front(machine, &limits, *resource).filter(|&(front, _)| domain.range(front).least > 0).map(|(_, amount)| amount);
                PlacementConflict::Capacity {
                    machine: name(machine).clone(),
                    resource: *resource,
                    needed: asked.chain(machine.try_as_machine_ref().map(proxy).zip(front)).filter(|(_, amount)| *amount > 0).collect(),
                    held: occupancy.claims(machine, &limits, *resource).into_iter().flatten().filter(|(_, amount)| *amount > 0).collect(),
                    observed: limits.capacity(*resource),
                    others: Some(limits.occupied_bytes()).filter(|bytes| *resource == Resource::Memory && *bytes > 0),
                }
            }
            Limit::Port { machine, port } => {
                let starting = occupancy.requested(machine).filter(|holding| copies(holding.workload, machine) > 0);
                let claims = starting.chain(occupancy.holdings(machine)).filter(|Holding { demand, .. }| demand.ports.contains(port)).map(|holding| port_of(holding.workload));
                let claims = claims.chain(occupancy.fleet.claim(machine, *port).cloned()).collect();
                PlacementConflict::Port { machine: name(machine).clone(), port: *port, claims }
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

pub(super) fn incomparable<'held>(rates: &BTreeMap<&'held ComputeTarget, Option<Rate>>) -> Option<(&'held ComputeTarget, Option<Rate>)> {
    let currency = rates.values().flatten().next().map(|rate| rate.currency());
    rates.iter().find(|(_, rate)| rate.is_none_or(|rate| Some(rate.currency()) != currency)).map(|(&machine, &rate)| (machine, rate))
}

const fn name(target: &ComputeTarget) -> &Name {
    match target {
        ComputeTarget::Machine(machine) => machine.name(),
        ComputeTarget::Cluster(cluster) => cluster.name(),
    }
}

fn nanos(rate: Rate) -> i128 { (rate.hourly() * Decimal::from(1_000_000_000_u64)).to_i128().unwrap_or(i128::MAX) }

fn distinct(conflicts: impl IntoIterator<Item = PlacementConflict>) -> Vec<PlacementConflict> {
    conflicts.into_iter().fold(Vec::new(), |seen, conflict| if seen.contains(&conflict) { seen } else { iter::chain(seen, [conflict]).collect() })
}

fn unsuitable(workload: &Address, machine: &Id<{ Kind::Machine }>, reason: String) -> Limit<'static> {
    Limit::Stated(PlacementConflict::Unsuitable { workload: workload.clone(), machine: machine.name().clone(), reason })
}

fn port_of(workload: &Address) -> Site { Site::from(workload.clone()).key("port") }
