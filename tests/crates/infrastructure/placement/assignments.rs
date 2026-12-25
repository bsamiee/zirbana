use core::cmp::Reverse;
use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::SolveOptions;
use nonempty_collections::{NEBTreeSet, nebts};
use proptest::array::{uniform2, uniform3};
use proptest::bool::weighted;
use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy, any, prop_assert, prop_assert_eq, prop_oneof};
use proptest::sample::select;
use proptest::{option, property_test};
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana::app::process::Cpus;
use zirbana::project::{Document, DocumentError};
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind};
use zirbana_placement::PlanError;
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::placement::{Placement, placed};
use zirbana_placement::scheduling::{Compute, Evidence, FailureDomain, Limits, Passed, Price, Resource, Schedule};
use zirbana_placement::selection::Change;
use zirbana_placement::services::NativeNames;
use zirbana_placement_tests::{Backend, changed, deployed, observed, partly_read, solved};
use zirbana_project_tests::decode;

use crate::{Failure, backend};

// --- [VALUES] --------------------------------------------------------------------------

const ELSEWHERE: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);

const LOG_BYTES: u64 = 50_000_000;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Work {
    demand: [u64; 3],
    port: Option<u16>,
    copies: Option<u16>,
    on: Vec<usize>,
    calls: Vec<usize>,
    running: Vec<usize>,
    limit: Option<u64>,
    is_chosen: bool,
}

impl Work {
    fn needs(&self, is_new: bool, is_read: bool) -> [u64; 4] {
        let [cpus, gibibytes, gpus] = self.demand;
        let reserved = self.limit.map_or(gibibytes, |limit| limit.max(gibibytes));
        [cpus, if is_read { reserved } else { gibibytes }, gpus, u64::from(is_new && is_read)]
    }

    fn choices(&self, hosts: usize) -> Vec<Vec<usize>> {
        let spread = |chosen: Vec<usize>| (0..hosts).map(|host| chosen.iter().filter(|held| **held == host).count()).collect();
        match self.copies {
            None => vec![spread(self.on.clone())],
            Some(count) => self.on.iter().copied().combinations_with_replacement(count.into()).map(spread).collect(),
        }
    }
}

#[derive(Debug, Clone)]
struct Fleet {
    hosts: Vec<Limits>,
    logins: Vec<Option<u16>>,
    work: Vec<Work>,
}

impl Fleet {
    fn document(&self) -> Result<Document, DocumentError> {
        let apps = self.work.iter().enumerate().map(|(index, work)| {
            let [cpus, gibibytes, gpus] = work.demand;
            let counted = |count: u64, value: Value| (count > 0).then_some(value);
            let sizes = [("cpus", counted(cpus, json!(cpus))), ("memory", counted(gibibytes, json!(format!("{gibibytes}GiB")))), ("gpus", counted(gpus, json!(gpus)))];
            let web = sizes.into_iter().chain([("port", work.port.map(Value::from))]).filter_map(|(field, value)| Some((field, value?))).collect::<BTreeMap<_, _>>();
            let calls = work.calls.iter().map(|called| (format!("a{called}"), json!({"process": format!("app:a{called}/process:web")}))).collect::<BTreeMap<_, _>>();
            json!({"id": format!("app:a{index}"), "source": {"node": {"path": format!("a{index}")}}, "processes": {"web": web}, "resources": calls})
        });
        let place = self.work.iter().enumerate().map(|(index, work)| {
            let on = work.on.iter().map(|host| format!("machine:m{host}")).collect::<Vec<_>>();
            json!({"workload": format!("app:a{index}/process:web"), "on": on, "replicas": work.copies.map_or_else(|| json!("each"), |count| json!(count))})
        });
        let machines = (0..self.hosts.len()).map(|host| match self.logins.get(host).copied().flatten() {
            Some(port) =>
                json!({"id": format!("machine:m{host}"), "capacity": {"digitalocean.droplet": {"region": "fra1", "size": "s-1vcpu-1gb"}}, "existing": host.to_string(), "connection": {"port": port}}),
            None => json!({"id": format!("machine:m{host}"), "capacity": {"ssh": {"host": format!("m{host}.example.net")}}}),
        });
        let environment = json!({"id": "environment:production", "machines": machines.collect::<Vec<_>>(), "place": place.collect::<Vec<_>>()});
        decode(&json!({"schema": "<version>", "backend": "studio", "apps": apps.collect::<Vec<_>>(), "environments": [environment]}).to_string())
    }

    fn evidence(&self) -> Result<Evidence, Failure> {
        let machines = self.hosts.iter().enumerate().map(|(host, held)| Ok((format!("m{host}").parse()?, held.clone())));
        let running = self.work.iter().enumerate().filter(|(_, work)| work.running.iter().any(|copies| *copies > 0)).map(|(index, work)| {
            let hosts = work.running.iter().enumerate().filter(|(_, copies)| **copies > 0).map(|(host, copies)| Ok((format!("m{host}").parse()?, *copies)));
            Ok((format!("app:a{index}/process:web").parse()?, hosts.collect::<Result<_, Failure>>()?))
        });
        let limited = self.work.iter().enumerate().filter_map(|(index, work)| Some((index, work.demand.map(|amount| u16::try_from(amount).ok().and_then(NonZero::new)), work.limit?)));
        let compute = limited
            .map(|(index, [cpus, _, gpus], limit)| Ok((format!("app:a{index}/process:web").parse()?, Compute { cpus: cpus.map(Cpus::from), memory: NonZero::new(limit << 30).map(Size), gpus, .. })));
        let (machines, running) = (machines.collect::<Result<_, Failure>>()?, running.collect::<Result<_, Failure>>()?);
        Ok(Evidence { machines, running, compute: compute.collect::<Result<_, Failure>>()?, ..Evidence::default() })
    }

    fn schedule(&self) -> Result<Schedule, Failure> { self.scheduled(self.evidence()?) }

    fn scheduled(&self, evidence: Evidence) -> Result<Schedule, Failure> {
        let document = self.document()?;
        let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
        let chosen = self.work.iter().positions(|work| work.is_chosen).map(|index| format!("app:a{index}").parse::<Address>()).collect::<Result<_, _>>()?;
        let change = Change { chosen: NEBTreeSet::try_from_set(chosen), .. };
        Ok(placed(&document, environment, &NativeNames::default()).map_err(PlanError::Refused)?.schedule(&document, environment, change, evidence))
    }

    fn chosen(&self) -> BTreeSet<usize> {
        let chosen = self.work.iter().positions(|work| work.is_chosen).collect::<BTreeSet<_>>();
        if chosen.is_empty() { (0..self.work.len()).collect() } else { chosen }
    }

    fn placement(&self) -> Result<Option<Placement>, Failure> {
        match self.schedule()?.solve(SolveOptions::default()) {
            Err(PlanError::Conflicts(_)) => Ok(None),
            placement => Ok(Some(placement?)),
        }
    }

    fn placed(&self, placement: &Placement) -> BTreeMap<usize, Vec<usize>> {
        let on = placement.allocations().map(|held| ((held.workload.to_string(), held.machine.to_string()), held.copies)).collect::<BTreeMap<_, _>>();
        let copies = |index: usize| (0..self.hosts.len()).map(|host| on.get(&(format!("app:a{index}/process:web"), format!("machine:m{host}"))).copied().unwrap_or(0)).collect();
        let is_refused = |index: &usize| placement.refused.keys().any(|address| address.to_string() == format!("app:a{index}"));
        self.with_calls(self.chosen().into_iter().filter(|index| !is_refused(index))).into_iter().map(|index| (index, copies(index))).collect()
    }

    fn with_calls(&self, chosen: impl IntoIterator<Item = usize>) -> BTreeSet<usize> {
        let mut closed = chosen.into_iter().collect::<BTreeSet<_>>();
        while let Some(called) = closed.iter().filter_map(|index| self.work.get(*index)).flat_map(|work| &work.calls).copied().find(|called| !closed.contains(called)) {
            closed.insert(called);
        }
        closed
    }

    fn standing<'fleet>(&'fleet self, placed: &'fleet BTreeMap<usize, Vec<usize>>) -> impl Iterator<Item = (&'fleet Work, &'fleet Vec<usize>, bool)> + Clone {
        self.work.iter().enumerate().map(|(index, work)| placed.get(&index).map_or((work, &work.running, false), |copies| (work, copies, true)))
    }

    fn amounts(&self, placed: &BTreeMap<usize, Vec<usize>>, (host, resource): (usize, usize), is_new: bool) -> BTreeMap<usize, u64> {
        let is_read = self.hosts.get(host).is_some_and(|held| capacity(held).get(resource).is_some_and(Option::is_some));
        let held = self.standing(placed).enumerate().filter(|(_, (.., new))| *new == is_new);
        held.filter_map(|(index, (work, copies, _))| Some((index, work.needs(is_new, is_read).get(resource)? * u64::try_from(*copies.get(host)?).ok()?))).filter(|(_, amount)| *amount > 0).collect()
    }

    fn overloaded(&self, placed: &BTreeMap<usize, Vec<usize>>) -> BTreeSet<usize> {
        let is_overloaded = |(host, held): &(usize, &Limits)| {
            let here = self.standing(placed).filter(|(_, copies, _)| copies.get(*host).is_some_and(|count| *count > 0)).collect::<Vec<_>>();
            let taken = |resource: usize, is_new: bool| self.amounts(placed, (*host, resource), is_new).into_values().sum::<u64>();
            let short = capacity(held).into_iter().enumerate().any(|(resource, read)| taken(resource, true) > read.unwrap_or(0).saturating_sub(taken(resource, false)));
            let clashing = here.iter().array_combinations().any(|[(left, _, first), (right, _, second)]| left.port.is_some() && left.port == right.port && (*first || *second));
            let is_taken = |port: u16| held.listeners.iter().any(|socket| socket.port() == port && socket.ip() != ELSEWHERE);
            let shut_out = here.iter().any(|(work, _, is_new)| *is_new && work.port.is_some_and(|port| is_taken(port) || self.logins.get(*host) == Some(&Some(port))));
            here.iter().any(|(.., is_new)| *is_new) && (!held.available || short || clashing || shut_out)
        };
        self.hosts.iter().enumerate().filter(is_overloaded).map(|(host, _)| host).collect()
    }

    fn is_connected(&self, placed: &BTreeMap<usize, Vec<usize>>) -> bool {
        self.standing(placed).all(|(work, copies, is_new)| {
            let reaches = |target: &Vec<usize>| iter::zip(copies, target).all(|(calling, called)| *calling == 0 || *called > 0);
            work.calls.iter().all(|called| placed.get(called).map_or(!is_new, reaches))
        })
    }

    fn answers(&self, chosen: &BTreeSet<usize>) -> Vec<BTreeMap<usize, Vec<usize>>> {
        let choices = chosen.iter().filter_map(|index| Some(self.work.get(*index)?.choices(self.hosts.len())));
        let all = choices.multi_cartesian_product().map(|copies| chosen.iter().copied().zip(copies).collect());
        all.filter(|placed| self.overloaded(placed).is_empty() && self.is_connected(placed)).collect()
    }

    fn room(&self, changing: &BTreeSet<usize>, (index, host): (usize, usize)) -> Option<usize> {
        let mut staying = self.clone();
        staying.work.iter_mut().enumerate().filter(|(at, _)| changing.contains(at)).for_each(|(_, work)| work.running.fill(0));
        let (work, on_host) = (self.work.get(index)?, |copies: usize| (0..self.hosts.len()).map(|at| if at == host { copies } else { 0 }).collect::<Vec<_>>());
        let copies = work.copies.map_or(work.on.len(), usize::from);
        let is_reached = staying
            .work
            .iter()
            .filter(|caller| caller.calls.contains(&index))
            .flat_map(|caller| caller.running.iter().positions(|count| *count > 0))
            .all(|from| work.on.contains(&from) && (copies > 1 || from == host));
        let is_allowed = is_reached && work.on.contains(&host) && work.calls.iter().filter_map(|called| self.work.get(*called)).all(|called| called.on.contains(&host));
        (1..=work.copies.unwrap_or(1).into()).filter(|count| is_allowed && staying.overloaded(&BTreeMap::from([(index, on_host(*count))])).is_empty()).max()
    }

    fn prices(&self, changing: &BTreeSet<usize>) -> Option<BTreeMap<usize, &Price>> {
        let is_vacant = |host: usize| self.work.iter().enumerate().all(|(at, work)| changing.contains(&at) || work.running.get(host).is_none_or(|count| *count == 0));
        let open = self.hosts.iter().enumerate().filter(|(host, _)| is_vacant(*host) && changing.iter().any(|index| self.room(changing, (*index, *host)).is_some()));
        open.map(|(host, held)| Some((host, held.cost.as_ref()?))).collect::<Option<BTreeMap<_, _>>>().filter(|prices| prices.values().map(|price| &price.currency).all_equal())
    }

    fn merit(&self, placed: &BTreeMap<usize, Vec<usize>>, prices: Option<&BTreeMap<usize, &Price>>) -> ([usize; 3], Reverse<Decimal>) {
        let new = || placed.iter().filter_map(|(index, copies)| Some((self.work.get(*index)?, copies)));
        let used = |copies: &Vec<usize>| copies.iter().positions(|count| *count > 0).collect::<BTreeSet<_>>();
        let kept = new().flat_map(|(work, copies)| iter::zip(&work.running, copies)).map(|(before, after)| before.min(after)).sum();
        let domains = |copies: &Vec<usize>| used(copies).into_iter().filter_map(|host| self.hosts.get(host)?.failure_domain.as_ref()).collect::<BTreeSet<_>>().len();
        let spread = new().filter(|(_, copies)| copies.iter().sum::<usize>() > 1).map(|(_, copies)| domains(copies)).sum();
        let bought = new().flat_map(|(_, copies)| used(copies)).collect::<BTreeSet<_>>();
        let cost = bought.iter().filter_map(|host| Some(prices?.get(host)?.per_second)).sum();
        ([kept, spread, new().map(|(_, copies)| used(copies).len()).sum()], Reverse(cost))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn capacity(held: &Limits) -> [Option<u64>; 4] {
    [held.cpus.map(u64::from), held.memory_bytes.map(|bytes| bytes.saturating_sub(held.reserved_bytes) >> 30), held.gpus.map(u64::from), held.disk_bytes.map(|bytes| bytes / LOG_BYTES)]
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn hosts() -> impl Strategy<Value = Limits> {
    let priced = option::weighted(0.95, (select(vec!["EUR", "EUR", "EUR", "EUR", "EUR", "EUR", "EUR", "USD"]), 0_i64..=5));
    let amounts = (uniform3(option::weighted(0.95, 2_u32..=8)), option::weighted(0.8, 1_u64..=8));
    let listeners = select(vec![(Ipv4Addr::UNSPECIFIED, 3000), (Ipv4Addr::LOCALHOST, 4000), (ELSEWHERE, 3000), (ELSEWHERE, 4000)]).prop_map(SocketAddr::from);
    let others = (option::weighted(0.3, listeners), select(vec![0_u64, 0, 0, 1, 2]));
    let parts = (weighted(0.95), amounts, option::of(select(vec!["fra1", "nyc3"])), priced, others);
    parts.prop_map(|(available, ([cpus, gibibytes, gpus], logs), location, price, (listener, reserved))| Limits {
        available,
        cpus,
        memory_bytes: gibibytes.map(|count| u64::from(count) << 30),
        reserved_bytes: reserved << 30,
        gpus,
        disk_bytes: logs.map(|count| count * LOG_BYTES),
        listeners: listener.into_iter().collect(),
        failure_domain: location.map(|location| FailureDomain { provider: "aws".to_owned(), location: location.to_owned() }),
        cost: price.map(|(currency, rate)| Price { currency: currency.to_owned(), per_second: rate.into() }),
        ..Limits::default()
    })
}

fn fleets() -> impl Strategy<Value = (Fleet, Vec<Limits>)> {
    (select(vec![1_usize, 2, 2, 3, 3]), 1_usize..=3).prop_flat_map(|(size, count)| {
        let (needs, publishes, replicas) = (uniform3(select(vec![0_u64, 0, 1, 2])), option::weighted(0.25, select(vec![3000_u16, 4000])), option::weighted(0.85, 1_u16..=3));
        let requested = (needs, publishes, replicas, vec(weighted(0.8), size), vec(any::<bool>(), count), vec(0_usize..=2, size), weighted(0.5), option::of(0_u64..=3), weighted(0.6));
        let logins = vec(option::weighted(0.25, select(vec![3000_u16, 4000])), size);
        (vec(hosts(), size), logins, vec(requested, count), vec(hosts(), size)).prop_map(move |(hosts, logins, drawn, later)| {
            let calls = drawn.iter().enumerate().map(|(index, (_, _, _, _, calls, ..))| (0..index).filter(|called| calls.get(*called) == Some(&true)).collect::<Vec<_>>()).collect::<Vec<_>>();
            let work = drawn.into_iter().zip(&calls).enumerate().map(|(index, ((demand, port, copies, on, _, running, is_running, limit, is_chosen), called))| {
                let is_called = calls.iter().flatten().contains(&index);
                let running = if is_running && !is_called { running } else { vec![0; size] };
                let limit = limit.filter(|_| running.iter().any(|held| *held > 0));
                let on = on.iter().positions(|is_allowed| *is_allowed).collect::<Vec<_>>();
                Work { demand, port: port.or_else(|| is_called.then_some(5000)), copies, on: if on.is_empty() { (0..size).collect() } else { on }, calls: called.clone(), running, limit, is_chosen }
            });
            (Fleet { hosts, logins, work: work.collect() }, later)
        })
    })
}

fn packings() -> impl Strategy<Value = Fleet> {
    let host = (uniform2(4_u32..=8), 5_i64..=9).prop_map(|([cpus, gibibytes], rate)| {
        let cost = Some(Price { currency: "EUR".to_owned(), per_second: rate.into() });
        Limits { available: true, cpus: Some(cpus), memory_bytes: Some(u64::from(gibibytes) << 30), cost, ..Limits::default() }
    });
    let work = (uniform2(1_u64..=4), 0_usize..=8, weighted(0.8)).prop_map(|([cpus, gibibytes], runs, is_chosen)| {
        let running = (0..4).map(|at| usize::from(at == runs)).collect();
        Work { demand: [cpus, gibibytes, 0], port: None, copies: Some(1), on: vec![0, 1, 2, 3], calls: Vec::new(), running, limit: None, is_chosen }
    });
    (vec(host, 4), vec(work, 4..=5)).prop_map(|(hosts, work)| Fleet { hosts, logins: Vec::new(), work })
}

fn exchanging() -> Fleet {
    let host = |cpus, memory_bytes, gpus, disk_bytes| Limits { available: true, cpus, memory_bytes, gpus: Some(gpus), disk_bytes, ..Limits::default() };
    let work = |demand, copies, on: &[usize], running: [usize; 3]| Work {
        demand,
        port: None,
        copies: Some(copies),
        on: on.to_vec(),
        calls: Vec::new(),
        running: running.to_vec(),
        limit: None,
        is_chosen: false,
    };
    Fleet {
        hosts: vec![host(Some(2), Some(3 << 30), 5, Some(LOG_BYTES)), host(None, None, 2, None), host(None, None, 2, None)],
        logins: vec![None; 3],
        work: vec![work([0, 0, 1], 2, &[1], [0; 3]), work([0, 0, 1], 3, &[0, 1, 2], [0; 3]), work([0, 1, 1], 1, &[0], [0, 1, 0])],
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn an_answer_keeps_every_limit_with_unread_amounts_taken_for_none_and_no_better_one_exists(#[strategy = prop_oneof![2 => fleets().prop_map(|(fleet, _)| fleet), 1 => packings()]] fleet: Fleet) {
    let placement = fleet.placement()?;
    let placed = placement.as_ref().map_or_default(|placement| fleet.placed(placement));
    let solved = placed.keys().copied().collect();
    let (answers, prices) = (fleet.answers(&solved), fleet.prices(&solved));
    let merit = |answer: &BTreeMap<usize, Vec<usize>>| fleet.merit(answer, prices.as_ref());
    prop_assert!(answers.contains(&placed), "{:?} breaks a limit", placed);
    prop_assert_eq!(Some(merit(&placed)), answers.iter().map(merit).max(), "merit of {:?}", placed);
    prop_assert_eq!(placement.and_then(|placement| placement.termination), None);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_service_is_placed_and_keeps_its_memory_whether_its_machine_could_be_measured_or_not(#[strategy = partly_read()] (backend, evidence): (Backend, Evidence)) {
    let Backend { document, environment } = backend;
    let reserved = |placement: &Placement| placement.allocations().map(|held| (held.workload.clone(), held.compute.memory)).collect::<BTreeMap<_, _>>();
    let before = solved(&document, &environment, evidence.clone())?;
    prop_assert_eq!(&before.refused, &BTreeMap::new());
    prop_assert_eq!(reserved(&solved(&document, &environment, deployed(&before, evidence))?), reserved(&before));
}

#[property_test]
fn an_app_is_refused_only_when_it_does_not_fit_beside_the_placed_ones(#[strategy = fleets()] (fleet, _): (Fleet, Vec<Limits>)) {
    let placed = fleet.placement()?.map_or_default(|placement| fleet.placed(&placement));
    let refused = fleet.chosen().into_iter().filter(|index| !placed.contains_key(index));
    let fitting = refused.filter(|index| !fleet.answers(&fleet.with_calls(placed.keys().copied().chain([*index]))).is_empty()).collect::<Vec<_>>();
    prop_assert_eq!(fitting, Vec::<usize>::new(), "each of these fits beside {:?}", placed);
}

#[property_test]
fn a_reviewed_assignment_that_keeps_every_limit_is_taken_as_it_is_also_where_a_better_one_exists(
    #[strategy = prop_oneof![7 => fleets().prop_map(|(fleet, _)| fleet), 1 => Just(exchanging())]] fleet: Fleet,
) {
    let Some(placement) = fleet.placement()?.filter(|_| fleet.work.iter().all(|work| work.calls.is_empty())) else { return Ok(()) };
    let solved = fleet.placed(&placement).into_keys().collect();
    let (answers, prices) = (fleet.answers(&solved), fleet.prices(&solved));
    let Some(reviewed) = answers.iter().min_by_key(|answer| fleet.merit(answer, prices.as_ref())) else { return Ok(()) };
    let on = |copies: &[usize]| copies.iter().enumerate().filter(|(_, count)| **count > 0).map(|(host, count)| Ok((format!("machine:m{host}").parse()?, *count))).collect::<Result<_, Failure>>();
    let stated = reviewed.iter().map(|(index, copies)| Ok((format!("app:a{index}/process:web").parse()?, on(copies)?))).collect::<Result<_, Failure>>()?;
    let resumed = fleet.scheduled(Evidence { reviewed: stated, ..fleet.evidence()? })?.solve(SolveOptions::default())?;
    prop_assert_eq!(&fleet.placed(&resumed), reviewed, "the solver alone chose {:?}", fleet.placed(&placement));
}

#[property_test]
fn newer_evidence_refuses_a_placement_on_each_overloaded_machine_with_the_amounts_it_lacks(#[strategy = fleets()] (fleet, later): (Fleet, Vec<Limits>)) {
    let Some(placement) = fleet.placement()? else { return Ok(()) };
    let (placed, document, changed) = (fleet.placed(&placement), fleet.document()?, Fleet { hosts: later, ..fleet });
    let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
    let conflicts = match placement.admit(&document, environment, &changed.evidence()?).1 {
        Err(PlanError::Conflicts(conflicts)) => conflicts.into_iter().collect::<Vec<_>>(),
        admitted => admitted.map(|()| Vec::new())?,
    };
    let refused = conflicts.iter().filter_map(PlacementConflict::machine).map(ToString::to_string).collect::<BTreeSet<_>>();
    prop_assert_eq!(refused, changed.overloaded(&placed).into_iter().map(|host| format!("m{host}")).collect::<BTreeSet<_>>(), "machines that hold {:?}", placed);
    for conflict in &conflicts {
        let PlacementConflict::Capacity { machine, resource, needed, held, .. } = conflict else { continue };
        let host = machine.to_string().trim_start_matches('m').parse::<usize>()?;
        let (at, unit) = match resource {
            Resource::Cpu => (0, 1000),
            Resource::Memory => (1, 1 << 30),
            Resource::Gpu => (2, 1),
            Resource::Disk => (3, LOG_BYTES),
        };
        let amounts =
            |is_new: bool| changed.amounts(&placed, (host, at), is_new).into_iter().map(|(index, amount)| (format!("app:a{index}/process:web"), u128::from(amount * unit))).collect::<BTreeMap<_, _>>();
        let told = [needed, held].map(|stated| stated.iter().map(|(workload, amount)| (workload.to_string(), *amount)).collect::<BTreeMap<_, _>>());
        prop_assert_eq!(told, [amounts(true), amounts(false)], "{:?}", conflict);
    }
}

#[property_test]
fn a_machine_is_eligible_for_the_copies_it_has_room_for_beside_what_stays(#[strategy = fleets()] (fleet, _): (Fleet, Vec<Limits>)) {
    let (schedule, changing) = (fleet.schedule()?, fleet.with_calls(fleet.chosen()));
    for (index, host) in changing.iter().copied().cartesian_product(0..fleet.hosts.len()) {
        let eligible = schedule.eligibility(&format!("app:a{index}/process:web").parse::<Address>()?)?;
        let got = eligible.get(&format!("machine:m{host}").parse::<Id<{ Kind::Machine }>>()?).and_then(|copies| Some(*copies.as_ref().ok()?.end()));
        prop_assert_eq!(got, fleet.room(&changing, (index, host)), "copies of a{} on m{}: {:?}", index, host, eligible);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_search_cut_short_keeps_every_limit_and_says_what_it_left(#[strategy = packings()] fleet: Fleet, #[strategy = 0_u64..=6] nodes: u64) {
    let mut options = SolveOptions::default();
    options.node_limit = Some(nodes);
    let placement = match fleet.schedule()?.solve(options) {
        Err(PlanError::Conflicts(_) | PlanError::Interrupted { .. }) => return Ok(()),
        placement => placement?,
    };
    let placed = fleet.placed(&placement);
    let solved = placed.keys().copied().collect();
    let (answers, prices) = (fleet.answers(&solved), fleet.prices(&solved));
    prop_assert!(answers.contains(&placed), "{:?} breaks a limit", placed);
    let is_untried = placement.refused.values().flatten().any(|conflict| matches!(conflict, PlacementConflict::Untried(_)));
    let is_best = answers.iter().all(|other| fleet.merit(other, prices.as_ref()) <= fleet.merit(&placed, prices.as_ref()));
    prop_assert!(is_best || is_untried || placement.termination.is_some(), "{:?} passes for the best answer", placed);
}

#[property_test]
fn each_machine_passed_over_is_told_what_a_copy_there_would_lose(#[strategy = fleets()] (fleet, _): (Fleet, Vec<Limits>)) {
    let Some(placement) = fleet.placement()? else { return Ok(()) };
    let placed = fleet.placed(&placement);
    let solved = placed.keys().copied().collect();
    let (answers, prices) = (fleet.answers(&solved), fleet.prices(&solved));
    let (goals, Reverse(cost)) = fleet.merit(&placed, prices.as_ref());
    for (index, copies) in &placed {
        let choice = placement.choices.get(&format!("app:a{index}/process:web").parse::<Address>()?).ok_or(Failure::Missing("choice"))?;
        let allowed = fleet.work.get(*index).into_iter().flat_map(|work| work.on.iter().copied());
        for host in allowed.filter(|host| copies.get(*host) == Some(&0)) {
            let after = |leaving: usize| copies.iter().enumerate().map(|(at, held)| held + usize::from(at == host) - usize::from(at == leaving)).collect::<Vec<_>>();
            let moves = copies.iter().positions(|held| *held > 0).map(|leaving| iter::chain(placed.clone(), [(*index, after(leaving))]).collect::<BTreeMap<_, _>>());
            let nearest = moves.filter(|moved| answers.contains(moved)).map(|moved| fleet.merit(&moved, prices.as_ref())).max();
            let passed = choice.passed.get(&format!("machine:m{host}").parse::<Id<{ Kind::Machine }>>()?);
            let is_true = match (passed, nearest) {
                (Some(Passed::Refused(_)), nearest) => nearest.is_none(),
                (Some(Passed::Fewer { goal, held, kept }), Some((reached, _))) => {
                    let lost = iter::zip(goals, reached).enumerate().find(|(_, (best, moved))| best != moved);
                    lost.is_some_and(|(at, (best, moved))| at == *goal as usize && best + kept == moved + held)
                }
                (Some(Passed::Costs(more)), Some((reached, Reverse(other)))) => reached == goals && prices.is_some() && more.per_second > Decimal::ZERO && other - cost == more.per_second,
                (Some(Passed::Incomparable { .. }), Some((reached, _))) => reached == goals && prices.is_none(),
                (Some(Passed::Equal), Some(nearest)) => nearest == (goals, Reverse(cost)),
                _ => false,
            };
            prop_assert!(is_true, "a{} on m{} beside {:?}: {:?}, where a copy moved there reaches {:?} of {:?}", index, host, placed, passed, nearest, (goals, cost));
        }
    }
}

#[rstest]
#[case::unknown_beside_a_known_one([None, Some(("EUR", 1))])]
#[case::of_two_currencies([Some(("EUR", 1)), Some(("USD", 2))])]
fn a_price_that_cannot_be_compared_decides_nothing(#[case] prices: [Option<(&'static str, i64)>; 2]) -> Result<(), Failure> {
    let chosen = |stated: [Option<(&'static str, i64)>; 2]| {
        let cost = |(currency, rate): (&str, i64)| Price { currency: currency.to_owned(), per_second: rate.into() };
        let hosts = stated.map(|price| Limits { available: true, cost: price.map(cost), ..Limits::default() });
        let fleet = Fleet {
            hosts: hosts.to_vec(),
            logins: Vec::new(),
            work: vec![Work { demand: [0; 3], port: None, copies: Some(1), on: vec![0, 1], calls: Vec::new(), running: vec![0, 0], limit: None, is_chosen: true }],
        };
        Ok::<_, Failure>(fleet.placement()?.map(|placement| fleet.placed(&placement)))
    };
    let [first, second] = prices;
    let unpriced = chosen([None, None])?;
    assert_eq!([chosen([first, second])?, chosen([second, first])?], [unpriced.clone(), unpriced], "{prices:?}");
    Ok(())
}

#[rstest]
#[case::three_that_fit_alone_and_not_together(
    [r#"{"cpus":3}"#; 3], "", None, &["app:shop/process:p0", "app:shop/process:p1", "app:shop/process:p2"],
        |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Capacity { resource: Resource::Cpu, needed, observed: Some(4000),
        .. } if needed.values().copied().collect::<Vec<_>>() == [3000, 3000])
)]
#[case::a_port_that_the_ingress_opens(
    [r#"{"port":80}"#, "{}", "{}"], r#","ingress":{"machine":"machine:web","addresses":["203.0.113.7"]},"zone":{"cloudflare.zone":{"id":"zone:example.com"}},"routes":[{"target":"container:search"}],
        "containers":[{"id":"container:search","image":"busybox:1.37.0","port":8080}],"place":[{"workload":"app:shop/process:p0","on":"machine:web"}]"#,
    None, &[], |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Port { port, .. } if port.get() == 80)
)]
#[case::a_port_of_the_ingress_that_another_project_holds(
    [r#"{"port":3000}"#, "{}", "{}"], r#","ingress":{"machine":"machine:web","addresses":["203.0.113.7"]},"zone":{"cloudflare.zone":{"id":"zone:example.com"}},
        "routes":[{"target":"app:shop/process:p0"}],"place":[{"workload":"app:shop/process:p0","on":"machine:web"}]"#,
    Some(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 80))), &[],
    |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Taken { machine, port, .. } if machine.as_ref() == "web" && port.get() == 80)
)]
fn a_refusal_names_who_does_not_fit_together_and_what_is_short(
    #[case] processes: [&str; 3],
    #[case] fields: &str,
    #[case] listener: Option<SocketAddr>,
    #[case] joint: &[&str],
    #[case] is_shortage: fn(&PlacementConflict) -> bool,
) -> Result<(), Failure> {
    let processes = processes.iter().enumerate().map(|(index, process)| format!(r#""p{index}":{process}"#)).join(",");
    let shop = format!(r#"{{"id":"app:shop","source":{{"node":{{"path":"shop"}}}},"processes":{{{processes}}}}}"#);
    let document = decode(&backend("", &["box", "web"], &[shop], fields))?;
    let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
    let mut evidence = observed(environment);
    evidence.machines.values_mut().for_each(|limits| (limits.cpus, limits.listeners) = (Some(4), listener.into_iter().collect()));
    let Err(PlanError::Conflicts(conflicts)) = changed(&document, environment, Change { chosen: Some(nebts!["app:shop".parse()?]), .. }, evidence) else { return Err(Failure::Missing("refusal")) };
    let together = conflicts.iter().filter_map(|conflict| if let PlacementConflict::Joint(workloads) = conflict { Some(workloads.iter().map(ToString::to_string)) } else { None });
    assert_eq!(together.flatten().collect::<Vec<_>>(), joint, "{conflicts:?}");
    assert!(conflicts.iter().any(is_shortage), "{conflicts:?}");
    Ok(())
}
