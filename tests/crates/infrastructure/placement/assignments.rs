use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::{cmp::Reverse, iter};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, nebts};
use proptest::array::{uniform2, uniform3};
use proptest::prelude::{Just, ProptestConfig, Strategy, any, prop_assert, prop_assert_eq, prop_oneof};
use proptest::{bool::weighted, collection::vec};
use proptest::{option, property_test, sample::select};
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana::hosting::ResourceKind;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind};
use zirbana::{Document, DocumentError};
use zirbana_costs::rates::{Period, Rate};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::inventory::{Availability, Compute, Evidence, FailureDomain, Limits, Resource};
use zirbana_placement::placement::{Placement, placed};
use zirbana_placement::scheduling::{Passed, Schedule, SearchLimits};
use zirbana_placement::{PlacementConflict, PlanError, catalog::ServiceEngine};
use zirbana_placement::{selection::Change, services::NativeNames};
use zirbana_placement_tests::{Backend, changed, deployed, observed, partly_read, solved};
use zirbana_project_tests::decode;

use crate::{DB, Failure, backend, production, target, web_app};

// --- [VALUES] --------------------------------------------------------------------------

const ELSEWHERE: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);

const LOG_BYTES: u64 = 50_000_000;

const PROXY_MEBIBYTES: u64 = 64;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Workload {
    demand: [u64; 3],
    port: Option<u16> = None,
    copies: Option<u16>,
    on: Vec<usize>,
    calls: Vec<usize> = Vec::new(),
    running: Vec<usize>,
    limit: Option<u64> = None,
    is_chosen: bool = false,
}

impl Workload {
    fn needs(&self, host: usize, is_new: bool, is_read: bool) -> [u64; 4] {
        let [cpus, gibibytes, gpus] = self.demand;
        let here = self.running.get(host).is_some_and(|copies| *copies > 0);
        let memory = self.limit.filter(|_| is_read && here).map_or(gibibytes, |limit| limit.max(gibibytes));
        [cpus, memory << 10, gpus, u64::from(is_new && is_read)]
    }

    fn choices(&self, hosts: usize) -> Vec<Vec<usize>> {
        let spread = |chosen: &[usize]| (0..hosts).map(|host| chosen.iter().filter(|held| **held == host).count()).collect();
        match self.copies {
            None => vec![spread(&self.on)],
            Some(count) => self.on.iter().copied().combinations_with_replacement(count.into()).map(|chosen| spread(&chosen)).collect(),
        }
    }
}

#[derive(Debug, Clone)]
struct Fleet {
    hosts: Vec<Limits>,
    logins: Vec<Option<u16>>,
    work: Vec<Workload>,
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
        let limited = self.work.iter().enumerate().filter_map(|(index, work)| Some((index, work, work.limit?)));
        let compute = limited.map(|(index, work, limit)| {
            let limits = Compute { memory: NonZero::new(limit << 30).map(Size), .. };
            let hosts = occupied(&work.running).map(|host| Ok((format!("m{host}").parse()?, limits)));
            Ok((format!("app:a{index}/process:web").parse()?, hosts.collect::<Result<_, Failure>>()?))
        });
        let (machines, running) = (machines.collect::<Result<_, Failure>>()?, running.collect::<Result<_, Failure>>()?);
        Ok(Evidence { machines, running, compute: compute.collect::<Result<_, Failure>>()?, ..Evidence::default() })
    }

    fn schedule(&self) -> Result<Schedule, Failure> { self.scheduled(self.evidence()?) }

    fn scheduled(&self, evidence: Evidence) -> Result<Schedule, Failure> {
        let document = self.document()?;
        let environment = target(&document)?;
        let chosen = self.work.iter().positions(|work| work.is_chosen).map(|index| format!("app:a{index}").parse::<Address>()).collect::<Result<_, _>>()?;
        let change = Change { chosen: NEBTreeSet::try_from_set(chosen), .. };
        Ok(placed(&document, environment, &NativeNames::default()).map_err(PlanError::Refused)?.schedule(environment, change, evidence))
    }

    fn chosen(&self) -> BTreeSet<usize> {
        let chosen = self.work.iter().positions(|work| work.is_chosen).collect::<BTreeSet<_>>();
        if chosen.is_empty() { (0..self.work.len()).collect() } else { chosen }
    }

    fn placement(&self) -> Result<Option<Placement>, Failure> {
        match self.schedule()?.solve(SearchLimits::default()) {
            Err(PlanError::Conflicts(_)) => Ok(None),
            placement => Ok(Some(placement?)),
        }
    }

    fn assignments(&self, placement: &Placement) -> BTreeMap<usize, Vec<usize>> {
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

    fn standing<'fleet>(&'fleet self, placed: &'fleet BTreeMap<usize, Vec<usize>>) -> impl Iterator<Item = (&'fleet Workload, &'fleet Vec<usize>, bool)> + Clone {
        self.work.iter().enumerate().map(|(index, work)| placed.get(&index).map_or((work, &work.running, false), |copies| (work, copies, true)))
    }

    fn amounts(&self, placed: &BTreeMap<usize, Vec<usize>>, (host, resource): (usize, usize), is_new: bool) -> BTreeMap<String, u64> {
        let is_read = self.hosts.get(host).is_some_and(|held| capacity(held).get(resource).is_some_and(Option::is_some));
        let held = self.standing(placed).enumerate().filter(|(_, (.., new))| *new == is_new);
        let held =
            held.filter_map(|(index, (work, copies, _))| Some((format!("app:a{index}/process:web"), work.needs(host, is_new, is_read).get(resource)? * u64::try_from(*copies.get(host)?).ok()?)));
        let proxy = (resource == 1 && is_read && self.fronted(placed, host) == Some(is_new)).then(|| (format!("instance:reverse-proxy-m{host}"), PROXY_MEBIBYTES));
        held.chain(proxy).filter(|(_, amount)| *amount > 0).collect()
    }

    fn fronted(&self, placed: &BTreeMap<usize, Vec<usize>>, host: usize) -> Option<bool> {
        let runs = |copies: &[usize]| copies.get(host).is_some_and(|count| *count > 0);
        let callers = self.standing(placed).filter(|(work, copies, is_new)| (*is_new || occupied(copies).next().is_some()) && work.calls.iter().any(|called| placed.contains_key(called)));
        let is_prepared = |work: &Workload| work.on.contains(&host) && self.hosts.get(host).is_some_and(|held| held.availability == Availability::Active);
        let fronts = callers.filter(|(work, copies, _)| self.hosts.len() > 1 && (runs(copies) || is_prepared(work)));
        fronts.map(|(_, copies, is_new)| is_new || !runs(copies)).min()
    }

    fn overloaded(&self, placed: &BTreeMap<usize, Vec<usize>>) -> BTreeSet<usize> {
        let is_overloaded = |(host, held): &(usize, &Limits)| {
            let here = self.standing(placed).filter(|(_, copies, _)| copies.get(*host).is_some_and(|count| *count > 0)).collect::<Vec<_>>();
            let taken = |resource: usize, is_new: bool| self.amounts(placed, (*host, resource), is_new).into_values().sum::<u64>();
            let short = capacity(held).into_iter().enumerate().any(|(resource, read)| taken(resource, true) > read.unwrap_or(0).saturating_sub(taken(resource, false)));
            let clashing = here.iter().array_combinations().any(|[(left, _, first), (right, _, second)]| left.port.is_some() && left.port == right.port && (*first || *second));
            let is_taken = |port: u16| held.listeners.iter().any(|socket| socket.port() == port && socket.ip() != ELSEWHERE);
            let shut_out = here.iter().any(|(work, _, is_new)| *is_new && work.port.is_some_and(|port| is_taken(port) || self.logins.get(*host) == Some(&Some(port))));
            short || here.iter().any(|(.., is_new)| *is_new) && (held.availability != Availability::Active || clashing || shut_out)
        };
        self.hosts.iter().enumerate().filter(is_overloaded).map(|(host, _)| host).collect()
    }

    fn is_connected(&self, placed: &BTreeMap<usize, Vec<usize>>) -> bool {
        self.standing(placed).all(|(work, copies, is_new)| {
            let reaches = |target: &Vec<usize>| iter::zip(copies, target).all(|(calling, called)| *calling == 0 || *called > 0);
            work.calls.iter().all(|called| placed.get(called).map_or(!is_new, reaches))
        })
    }

    fn feasible(&self, chosen: &BTreeSet<usize>) -> Vec<BTreeMap<usize, Vec<usize>>> {
        let choices = chosen.iter().filter_map(|index| Some(self.work.get(*index)?.choices(self.hosts.len())));
        let all = choices.multi_cartesian_product().map(|copies| chosen.iter().copied().zip(copies).collect());
        all.filter(|placed| self.overloaded(placed).is_empty() && self.is_connected(placed)).collect()
    }

    fn fits(&self, changing: &BTreeSet<usize>, (index, host): (usize, usize)) -> bool {
        let work = self.work.get(index);
        let on = |workload: usize| self.work.get(workload).is_some_and(|work| work.on.contains(&host));
        let copies = work.map_or(0, |work| work.copies.map_or(work.on.len(), usize::from));
        let mut callers = self.work.iter().enumerate().filter(|(at, caller)| !changing.contains(at) && caller.calls.contains(&index)).flat_map(|(_, caller)| occupied(&caller.running));
        let reaches = |from: usize| self.hosts.get(from).is_some_and(|machine| machine.availability == Availability::Active) && work.is_some_and(|work| work.on.contains(&from));
        let replicas = |workload| (0..self.hosts.len()).map(|at| usize::from(workload == index && at == host)).collect();
        let alone = changing.iter().map(|&workload| (workload, replicas(workload))).collect();
        on(index) && work.is_some_and(|work| work.calls.iter().copied().all(on)) && callers.all(|from| reaches(from) && (copies > 1 || from == host)) && !self.overloaded(&alone).contains(&host)
    }

    fn prices(&self, changing: &BTreeSet<usize>) -> Option<BTreeMap<usize, Rate>> {
        let is_vacant = |host: usize| self.work.iter().enumerate().all(|(at, work)| changing.contains(&at) || work.running.get(host).is_none_or(|count| *count == 0));
        let open = self.hosts.iter().enumerate().filter(|(host, _)| is_vacant(*host) && changing.iter().any(|index| self.fits(changing, (*index, *host))));
        open.map(|(host, held)| Some((host, held.cost?))).collect::<Option<BTreeMap<_, _>>>().filter(|prices| prices.values().map(|rate| rate.currency()).all_equal())
    }

    fn score(&self, placed: &BTreeMap<usize, Vec<usize>>, prices: Option<&BTreeMap<usize, Rate>>) -> ([usize; 3], Reverse<Decimal>) {
        let running = placed.iter().filter_map(|(index, copies)| Some(iter::zip(&self.work.get(*index)?.running, copies)));
        let kept = running.flatten().map(|(before, after)| before.min(after)).sum();
        let domains = |copies: &Vec<usize>| occupied(copies).filter_map(|host| self.hosts.get(host)?.failure_domain.as_ref()).collect::<BTreeSet<_>>().len();
        let spread = placed.values().filter(|copies| copies.iter().sum::<usize>() > 1).map(domains).sum();
        let machines = placed.values().flat_map(|copies| occupied(copies));
        let cost = machines.clone().unique().filter_map(|host| Some(prices?.get(&host)?.hourly())).sum();
        ([spread, machines.count(), kept], Reverse(cost))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn rated((currency, hourly): (&str, i64)) -> Option<Rate> { Rate::new(hourly.into(), currency.parse().ok()?, Period::Hour).ok() }

fn occupied(copies: &[usize]) -> impl Iterator<Item = usize> + Clone { copies.iter().positions(|count| *count > 0) }

fn capacity(held: &Limits) -> [Option<u64>; 4] {
    let memory = held.memory_bytes.map(|bytes| bytes.saturating_sub(held.reserved_bytes).saturating_sub(held.unreserved_bytes) >> 20);
    [held.cpus.map(u64::from), memory, held.gpus.map(u64::from), held.disk_bytes.map(|bytes| bytes / LOG_BYTES)]
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn hosts() -> impl Strategy<Value = Limits> {
    let priced = option::weighted(0.95, (prop_oneof![7 => Just("EUR"), 1 => Just("USD")], 0_i64..=5));
    let amounts = (uniform3(option::weighted(0.95, 2_u32..=8)), option::weighted(0.8, 1_u64..=8));
    let listeners = select(vec![(Ipv4Addr::UNSPECIFIED, 3000), (Ipv4Addr::LOCALHOST, 4000), (ELSEWHERE, 3000), (ELSEWHERE, 4000)]).prop_map(SocketAddr::from);
    let others = (option::weighted(0.3, listeners), select(vec![0_u64, 0, 0, 1, 2]));
    let parts = (weighted(0.95), amounts, option::of(select(vec!["fra1", "nyc3"])), priced, others);
    parts.prop_map(|(available, ([cpus, gibibytes, gpus], logs), location, price, (listener, reserved))| Limits {
        availability: if available { Availability::Active } else { Availability::Unreachable },
        cpus,
        memory_bytes: gibibytes.map(|count| u64::from(count) << 30),
        reserved_bytes: reserved << 30,
        gpus,
        disk_bytes: logs.map(|count| count * LOG_BYTES),
        listeners: listener.into_iter().collect(),
        failure_domain: location.map(|location| FailureDomain::Supplied { provider: "aws".to_owned(), location: location.to_owned() }),
        cost: price.and_then(rated),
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
                let on = if on.is_empty() { (0..size).collect() } else { on };
                Workload { demand, port: port.or_else(|| is_called.then_some(5000)), copies, on, calls: called.clone(), running, limit, is_chosen }
            });
            (Fleet { hosts, logins, work: work.collect() }, later)
        })
    })
}

fn packings() -> impl Strategy<Value = Fleet> {
    let host = (uniform2(4_u32..=8), 5_i64..=9).prop_map(|([cpus, gibibytes], rate)| {
        let cost = rated(("EUR", rate));
        Limits { availability: Availability::Active, cpus: Some(cpus), memory_bytes: Some(u64::from(gibibytes) << 30), cost, ..Limits::default() }
    });
    let work = (uniform2(1_u64..=4), 0_usize..=8, weighted(0.8)).prop_map(|([cpus, gibibytes], runs, is_chosen)| {
        let running = (0..4).map(|at| usize::from(at == runs)).collect();
        Workload { demand: [cpus, gibibytes, 0], copies: Some(1), on: (0..4).collect(), running, is_chosen, .. }
    });
    (vec(host, 4), vec(work, 4..=5)).prop_map(|(hosts, work)| Fleet { hosts, logins: Vec::new(), work })
}

fn exchanging() -> Fleet {
    let host = |cpus, memory_bytes, gpus, disk_bytes| Limits { availability: Availability::Active, cpus, memory_bytes, gpus: Some(gpus), disk_bytes, ..Limits::default() };
    let work = |demand, copies, on: &[usize], running: [usize; 3]| Workload { demand, copies: Some(copies), on: on.to_vec(), running: running.to_vec(), .. };
    Fleet {
        hosts: vec![host(Some(2), Some(3 << 30), 5, Some(LOG_BYTES)), host(None, None, 2, None), host(None, None, 2, None)],
        logins: vec![None; 3],
        work: vec![work([0, 0, 1], 2, &[1], [0; 3]), work([0, 0, 1], 3, &[0, 1, 2], [0; 3]), work([0, 1, 1], 1, &[0], [0, 1, 0])],
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn solver_maximizes_score_with_unknown_capacity_counted_as_zero(#[strategy = prop_oneof![2 => fleets().prop_map(|(fleet, _)| fleet), 1 => packings()]] fleet: Fleet) {
    let placement = fleet.placement()?;
    let placed = placement.as_ref().map_or_default(|placement| fleet.assignments(placement));
    let solved = placed.keys().copied().collect();
    let (answers, prices) = (fleet.feasible(&solved), fleet.prices(&solved));
    let merit = |answer: &BTreeMap<usize, Vec<usize>>| fleet.score(answer, prices.as_ref());
    prop_assert!(answers.contains(&placed), "{:?} breaks a limit", placed);
    prop_assert_eq!(Some(merit(&placed)), answers.iter().map(merit).max(), "merit of {:?}", placed);
    prop_assert_eq!(placement.and_then(|placement| placement.interruption), None);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn partial_measurements_preserve_service_memory_on_redeployment(#[strategy = partly_read()] (backend, evidence): (Backend, Evidence)) {
    let Backend { document, environment } = backend;
    let reserved = |placement: &Placement| placement.allocations().map(|held| (held.workload.clone(), held.compute.memory)).collect::<BTreeMap<_, _>>();
    let before = solved(&document, &environment, evidence.clone())?;
    prop_assert_eq!(&before.refused, &BTreeMap::new());
    prop_assert_eq!(reserved(&solved(&document, &environment, deployed(&before, evidence))?), reserved(&before));
}

#[property_test]
fn refused_apps_cannot_fit_with_scheduled_workloads(#[strategy = fleets()] (fleet, _): (Fleet, Vec<Limits>)) {
    let placed = fleet.placement()?.map_or_default(|placement| fleet.assignments(&placement));
    let refused = fleet.chosen().into_iter().filter(|index| !placed.contains_key(index));
    let fitting = refused.filter(|index| !fleet.feasible(&fleet.with_calls(placed.keys().copied().chain([*index]))).is_empty()).collect::<Vec<_>>();
    prop_assert_eq!(fitting, Vec::<usize>::new(), "each of these fits beside {:?}", placed);
}

#[property_test]
fn feasible_reviewed_assignments_override_higher_scores(#[strategy = prop_oneof![7 => fleets().prop_map(|(fleet, _)| fleet), 1 => Just(exchanging())]] fleet: Fleet) {
    let Some(placement) = fleet.placement()?.filter(|_| fleet.work.iter().all(|work| work.calls.is_empty())) else { return Ok(()) };
    let solved = fleet.assignments(&placement).into_keys().collect();
    let (answers, prices) = (fleet.feasible(&solved), fleet.prices(&solved));
    let Some(reviewed) = answers.iter().min_by_key(|answer| fleet.score(answer, prices.as_ref())) else { return Ok(()) };
    let on = |copies: &[usize]| copies.iter().enumerate().filter(|(_, count)| **count > 0).map(|(host, count)| Ok((format!("machine:m{host}").parse()?, *count))).collect::<Result<_, Failure>>();
    let stated = reviewed.iter().map(|(index, copies)| Ok((format!("app:a{index}/process:web").parse()?, Assignment::Machines(on(copies)?)))).collect::<Result<_, Failure>>()?;
    let resumed = fleet.scheduled(Evidence { assigned: stated, ..fleet.evidence()? })?.solve(SearchLimits::default())?;
    prop_assert_eq!(&fleet.assignments(&resumed), reviewed, "the solver alone chose {:?}", fleet.assignments(&placement));
}

#[property_test]
fn admission_reports_overloaded_machines_and_resource_demands(#[strategy = fleets()] (fleet, later): (Fleet, Vec<Limits>)) {
    let Some(placement) = fleet.placement()? else { return Ok(()) };
    let (placed, changed) = (fleet.assignments(&placement), Fleet { hosts: later, ..fleet });
    let conflicts = match placement.admit(&changed.evidence()?).result {
        Err(PlanError::Conflicts(conflicts)) => conflicts.into_iter().collect::<Vec<_>>(),
        admitted => admitted.map(|()| Vec::new())?,
    };
    let refused = conflicts.iter().filter_map(PlacementConflict::machine).map(ToString::to_string).collect::<BTreeSet<_>>();
    prop_assert_eq!(refused, changed.overloaded(&placed).into_iter().map(|host| format!("m{host}")).collect::<BTreeSet<_>>(), "machines that hold {:?}", placed);
    for conflict in &conflicts {
        let PlacementConflict::Capacity { machine, resource, needed, held, .. } = conflict else { continue };
        let host = machine.as_ref().trim_start_matches('m').parse::<usize>()?;
        let (at, unit) = match resource {
            Resource::Cpu => (0, 1000),
            Resource::Memory => (1, 1 << 20),
            Resource::Gpu => (2, 1),
            Resource::Disk => (3, LOG_BYTES),
        };
        let amounts = |is_new: bool| changed.amounts(&placed, (host, at), is_new).into_iter().map(|(workload, amount)| (workload, amount * unit)).collect::<BTreeMap<_, _>>();
        let told = [needed, held].map(|stated| stated.iter().map(|(workload, amount)| (workload.to_string(), *amount)).collect::<BTreeMap<_, _>>());
        prop_assert_eq!(told, [amounts(true), amounts(false)], "{:?}", conflict);
    }
}

#[test]
fn a_repair_moves_no_copy_from_a_machine_that_does_not_answer() -> Result<(), Failure> {
    let apps = ["away", "near", "split"].map(|name| web_app(name, "", r#"{"memory":"256MiB"}"#));
    let document = decode(&backend("", &["box", "web"], &apps, r#","place":[{"workload":"app:split/process:web","replicas":2}]"#))?;
    let environment = target(&document)?;
    let released = [("app:away/process:web", &["box"][..]), ("app:near/process:web", &["web"]), ("app:split/process:web", &["box", "web"])].map(|(process, machines)| {
        let hosts = machines.iter().map(|name| Ok((format!("machine:{name}").parse()?, 1))).collect::<Result<_, Failure>>()?;
        Ok::<_, Failure>((process.parse::<Address>()?, Assignment::Machines(hosts)))
    });
    let mut evidence = Evidence { assigned: released.into_iter().collect::<Result<_, _>>()?, ..observed(environment) };
    evidence.machines.get_mut(&"box".parse::<Name>()?).ok_or(Failure::Missing("machine"))?.availability = Availability::Unreachable;
    let placement = solved(&document, environment, evidence)?;
    let placed = placement.allocations().map(|held| (held.workload.to_string(), held.machine.to_string(), held.copies)).collect::<Vec<_>>();
    assert_eq!(placed, [("app:near/process:web".to_owned(), "machine:web".to_owned(), 1)]);
    assert_eq!(placement.refused.keys().map(ToString::to_string).collect::<Vec<_>>(), ["app:away", "app:split"]);
    Ok(())
}

#[rstest]
#[case::between_neighbors("app:shop")]
#[case::between_a_neighbor_and_the_selected_app("app:blog")]
fn admission_replaces_the_previous_limits_when_two_apps_exchange_capacity(#[case] chosen: Address) -> Result<(), Failure> {
    let apps = ["shop", "blog", "desk"].map(|name| web_app(name, "", r#"{"memory":"1GiB"}"#));
    let document = decode(&production(&apps, ""))?;
    let environment = target(&document)?;
    let web = "web".parse::<Name>()?;
    let mut evidence = observed(environment);
    evidence.machines.get_mut(&web).ok_or(Failure::Missing("machine"))?.memory_bytes = Some(4 << 30);
    let blog = "app:blog/process:web".parse::<Address>()?;
    let desk = "app:desk/process:web".parse::<Address>()?;
    evidence.running = ["app:shop/process:web".parse()?, blog.clone(), desk.clone()].map(|workload| (workload, BTreeMap::from([(web.clone(), 1)]))).into();
    let small = BTreeMap::from([(web.clone(), Compute { memory: Some("1GiB".parse()?), .. })]);
    let large = BTreeMap::from([(web, Compute { memory: Some("2GiB".parse()?), .. })]);
    evidence.compute = BTreeMap::from([(blog.clone(), large.clone()), (desk.clone(), small.clone())]);
    let placement = changed(&document, environment, Change { chosen: Some(nebts![chosen]), .. }, evidence.clone())?;
    evidence.compute = BTreeMap::from([(blog, small), (desk, large)]);
    Ok(placement.admit(&evidence).result?)
}

#[test]
fn each_machine_reserves_its_own_copy_limit_or_the_declared_minimum() -> Result<(), Failure> {
    let apps = [web_app("shop", "", r#"{"memory":"1GiB"}"#)];
    let place = r#","place":[{"workload":"app:shop/process:web","on":["machine:web","machine:box"],"replicas":"each"}]"#;
    let document = decode(&backend("", &["web", "box"], &apps, place))?;
    let environment = target(&document)?;
    let mut evidence = observed(environment);
    let (web, other) = ("web".parse::<Name>()?, "box".parse::<Name>()?);
    let owner = "app:shop/process:web".parse::<Address>()?;
    evidence.running.insert(owner.clone(), BTreeMap::from([(web.clone(), 1), (other.clone(), 1)]));
    let small = Compute { memory: Some("512MiB".parse()?), .. };
    let large = Compute { memory: Some("2GiB".parse()?), .. };
    evidence.compute.insert(owner, BTreeMap::from([(web.clone(), small), (other.clone(), large)]));
    evidence.machines.get_mut(&web).ok_or(Failure::Missing("machine"))?.memory_bytes = Some(1 << 30);
    let placement = solved(&document, environment, evidence)?;
    let reservations = placement.allocations().map(|held| (held.machine.name(), held.compute.memory)).collect::<BTreeMap<_, _>>();
    assert_eq!(reservations, BTreeMap::from([(&web, Some("1GiB".parse()?)), (&other, large.memory)]));
    Ok(())
}

#[rstest]
#[case::raised_limit(true, 1, Some("768MiB"))]
#[case::new_limit(false, 1, Some("768MiB"))]
#[case::new_copies(false, 3, None)]
fn admission_counts_a_higher_limit_on_an_unselected_app(#[case] running: bool, #[case] copies: usize, #[case] memory: Option<&str>) -> Result<(), Failure> {
    let apps = [web_app("shop", "", r#"{"memory":"512MiB"}"#), web_app("blog", "", r#"{"memory":"256MiB"}"#)];
    let document = decode(&production(&apps, ""))?;
    let environment = target(&document)?;
    let mut evidence = observed(environment);
    evidence.machines.values_mut().for_each(|limits| limits.memory_bytes = Some(1 << 30));
    let blog = "app:blog/process:web".parse::<Address>()?;
    let web = "web".parse::<Name>()?;
    evidence.running.extend(running.then(|| (blog.clone(), BTreeMap::from([(web.clone(), 1)]))));
    let placement = changed(&document, environment, Change { chosen: Some(nebts!["app:shop".parse()?]), .. }, evidence.clone())?;
    evidence.running.insert(blog.clone(), BTreeMap::from([(web.clone(), copies)]));
    evidence.compute.insert(blog.clone(), BTreeMap::from([(web.clone(), Compute { memory: memory.map(str::parse).transpose()?, .. })]));
    let Err(PlanError::Conflicts(conflicts)) = placement.admit(&evidence).result else { return Err(Failure::Missing("refusal")) };
    let expected = PlacementConflict::Capacity {
        machine: web,
        resource: Resource::Memory,
        needed: BTreeMap::from([("app:shop/process:web".parse()?, 512 << 20)]),
        held: BTreeMap::from([(blog, 768 << 20)]),
        observed: Some(1 << 30),
        others: None,
    };
    assert_eq!(conflicts.into_iter().collect::<Vec<_>>(), [expected]);
    Ok(())
}

#[test]
fn admission_sizes_postgres_after_fresh_invocations_and_outside_usage() -> Result<(), Failure> {
    let apps = [web_app("shop", DB, r#"{"memory":"1GiB"}"#), web_app("export", "", r#"{"run":"manual","memory":"1GiB"}"#)];
    let document = decode(&production(&apps, ""))?;
    let environment = target(&document)?;
    let web = "web".parse::<Name>()?;
    let mut evidence = observed(environment);
    evidence.machines.get_mut(&web).ok_or(Failure::Missing("machine"))?.memory_bytes = Some(12 << 30);
    let placement = changed(&document, environment, Change { chosen: Some(nebts!["app:shop".parse()?]), .. }, evidence.clone())?;
    let database = placement.resources.instances.first().ok_or(Failure::Missing("database"))?.address();
    let retained = "instance:archive".parse::<Address>()?;
    let export = "app:export/process:web".parse::<Address>()?;
    evidence.machines.get_mut(&web).ok_or(Failure::Missing("machine"))?.reserved_bytes = 1 << 30;
    evidence.retained.insert(retained.clone(), BTreeSet::from([web.clone()]));
    evidence.servers.insert(retained.clone(), (ResourceKind::Postgres.into(), ServiceEngine::Postgres));
    evidence.running.insert(retained.clone(), BTreeMap::from([(web.clone(), 1)]));
    evidence.compute.insert(retained, BTreeMap::from([(web.clone(), Compute { memory: Some("4GiB".parse()?), .. })]));
    evidence.running.insert(database.clone(), BTreeMap::from([(web.clone(), 1)]));
    evidence.compute.insert(database.clone(), BTreeMap::from([(web.clone(), Compute { memory: Some("7GiB".parse()?), .. })]));
    evidence.running.insert(export.clone(), BTreeMap::from([(web.clone(), 2)]));
    evidence.compute.insert(export, BTreeMap::from([(web.clone(), Compute { memory: Some("2GiB".parse()?), .. })]));
    let mut admit = |used| {
        evidence.machines.get_mut(&web).ok_or(Failure::Missing("machine"))?.unreserved_bytes = used;
        Ok::<_, Failure>(placement.admit(&evidence))
    };
    let quiet = admit(0)?;
    quiet.result?;
    let busy = admit(1 << 30)?;
    busy.result?;
    assert_eq!(quiet.memory.get(&database).map(|budgets| budgets.values().copied().collect::<Vec<_>>()), Some(vec!["2GiB".parse()?]));
    assert_eq!(busy.memory, quiet.memory);
    let Err(PlanError::Conflicts(conflicts)) = admit(3 << 30)?.result else { return Err(Failure::Missing("refusal")) };
    let occupied = |reason: &PlacementConflict| matches!(reason, PlacementConflict::Capacity { resource: Resource::Memory, others: Some(bytes), .. } if *bytes == 4 << 30);
    assert!(conflicts.iter().any(occupied), "{conflicts:?}");
    Ok(())
}

#[rstest]
#[case::app("app:shop/process:web", production(&[web_app("shop", "", r#"{"run":"manual","memory":"1GiB"}"#)], ""))]
#[case::container("container:batch", production(&[], r#","containers":[{"id":"container:batch","image":"busybox:1.37.0","run":"manual","memory":"1GiB"}]"#))]
fn an_active_invocation_uses_the_registration_once(#[case] owner: Address, #[case] stated: String) -> Result<(), Failure> {
    let document = decode(&stated)?;
    let environment = target(&document)?;
    let web = "web".parse::<Name>()?;
    let mut evidence = observed(environment);
    evidence.machines.get_mut(&web).ok_or(Failure::Missing("machine"))?.memory_bytes = Some(1 << 30);
    evidence.running.insert(owner.clone(), BTreeMap::from([(web.clone(), 1)]));
    let placement = solved(&document, environment, evidence.clone())?;
    evidence.running.insert(owner.clone(), BTreeMap::from([(web, 2)]));
    let admitted = placement.admit(&evidence).result;
    for outcome in [admitted, solved(&document, environment, evidence).map(drop)] {
        let Err(PlanError::Conflicts(conflicts)) = outcome else { return Err(Failure::Missing("refusal")) };
        let short = conflicts.iter().find_map(|reason| match reason {
            PlacementConflict::Capacity { resource: Resource::Memory, held, needed, .. } => Some([held, needed]),
            _ => None,
        });
        let bytes = short.into_iter().flatten().filter_map(|claims| claims.get(&owner)).sum::<u64>();
        assert_eq!(bytes, 2 << 30, "{conflicts:?}");
    }
    Ok(())
}

#[test]
fn admission_reserves_default_memory_when_a_retained_server_restarts() -> Result<(), Failure> {
    let document = decode(&production(&[web_app("shop", "", r#"{"memory":"512MiB"}"#)], ""))?;
    let environment = target(&document)?;
    let web = "web".parse::<Name>()?;
    let server = "instance:store".parse::<Address>()?;
    let mut evidence = observed(environment);
    evidence.machines.get_mut(&web).ok_or(Failure::Missing("machine"))?.memory_bytes = Some(1 << 30);
    evidence.servers.insert(server.clone(), (ResourceKind::Kv.into(), ServiceEngine::Valkey));
    evidence.retained.insert(server.clone(), BTreeSet::from([web.clone()]));
    let placement = solved(&document, environment, evidence.clone())?;
    evidence.running.insert(server.clone(), BTreeMap::from([(web.clone(), 1)]));
    let Err(PlanError::Conflicts(conflicts)) = placement.admit(&evidence).result else { return Err(Failure::Missing("refusal")) };
    let expected = PlacementConflict::Capacity {
        machine: web,
        resource: Resource::Memory,
        needed: BTreeMap::from([("app:shop/process:web".parse()?, 512 << 20)]),
        held: BTreeMap::from([(server, 1 << 30)]),
        observed: Some(1 << 30),
        others: None,
    };
    assert_eq!(conflicts.into_iter().collect::<Vec<_>>(), [expected]);
    Ok(())
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn limited_search_reports_incomplete_optimization(#[strategy = packings()] fleet: Fleet, #[strategy = 0_u64..=6] nodes: u64) {
    let placement = match fleet.schedule()?.solve(SearchLimits { nodes: Some(nodes), .. }) {
        Err(PlanError::Conflicts(_) | PlanError::Interrupted(_)) => return Ok(()),
        placement => placement?,
    };
    let placed = fleet.assignments(&placement);
    let solved = placed.keys().copied().collect();
    let (answers, prices) = (fleet.feasible(&solved), fleet.prices(&solved));
    prop_assert!(answers.contains(&placed), "{:?} breaks a limit", placed);
    let is_untried = placement.refused.values().flatten().any(|conflict| matches!(conflict, PlacementConflict::Untried(_)));
    let score = fleet.score(&placed, prices.as_ref());
    let is_best = answers.iter().all(|other| fleet.score(other, prices.as_ref()) <= score);
    prop_assert!(is_best || is_untried || placement.interruption.is_some(), "{:?} passes for the best answer", placed);
}

#[property_test]
fn machine_choices_explain_the_cost_of_moving_one_copy(#[strategy = fleets()] (fleet, _): (Fleet, Vec<Limits>)) {
    let Some(placement) = fleet.placement()? else { return Ok(()) };
    let placed = fleet.assignments(&placement);
    let solved = placed.keys().copied().collect();
    let (answers, prices) = (fleet.feasible(&solved), fleet.prices(&solved));
    let (goals, Reverse(cost)) = fleet.score(&placed, prices.as_ref());
    for (index, copies) in &placed {
        let choice = placement.choices.get(&format!("app:a{index}/process:web").parse::<Address>()?).ok_or(Failure::Missing("choice"))?;
        let allowed = fleet.work.get(*index).into_iter().flat_map(|work| work.on.iter().copied());
        for host in allowed.filter(|host| copies.get(*host) == Some(&0)) {
            let after = |leaving: usize| copies.iter().enumerate().map(|(at, held)| held + usize::from(at == host) - usize::from(at == leaving)).collect::<Vec<_>>();
            let moves = occupied(copies).map(|leaving| iter::chain(placed.clone(), [(*index, after(leaving))]).collect::<BTreeMap<_, _>>());
            let nearest = moves.filter(|moved| answers.contains(moved)).map(|moved| fleet.score(&moved, prices.as_ref())).max();
            let passed = choice.passed.get(&format!("machine:m{host}").parse::<Id<{ Kind::Machine }>>()?);
            let explained = match (passed, nearest) {
                (Some(Passed::Refused(_)), nearest) => nearest.is_none(),
                (Some(Passed::Fewer { goal, held, kept }), Some((reached, _))) => {
                    let lost = iter::zip(goals, reached).enumerate().find(|(_, (best, moved))| best != moved);
                    lost.is_some_and(|(at, (best, moved))| at == *goal as usize && best + kept == moved + held)
                }
                (Some(Passed::Costs(more)), Some((reached, Reverse(other)))) => reached == goals && prices.is_some() && more.hourly() > Decimal::ZERO && other - cost == more.hourly(),
                (Some(Passed::Incomparable { .. }), Some((reached, _))) => reached == goals && prices.is_none(),
                (Some(Passed::Equal), Some(nearest)) => nearest == (goals, Reverse(cost)),
                _ => false,
            };
            prop_assert!(explained, "a{} on m{} beside {:?}: {:?}, where a copy moved there reaches {:?} of {:?}", index, host, placed, passed, nearest, (goals, cost));
        }
    }
}

#[rstest]
#[case::unknown_beside_a_known_one([None, Some(("EUR", 1))])]
#[case::of_two_currencies([Some(("EUR", 1)), Some(("USD", 2))])]
fn incomparable_prices_leave_assignments_unchanged(#[case] prices: [Option<(&'static str, i64)>; 2]) -> Result<(), Failure> {
    let chosen = |stated: [Option<(&'static str, i64)>; 2]| {
        let hosts = stated.map(|price| Limits { availability: Availability::Active, cost: price.and_then(rated), ..Limits::default() });
        let work = vec![Workload { demand: [0; 3], copies: Some(1), on: vec![0, 1], running: vec![0, 0], is_chosen: true, .. }];
        let fleet = Fleet { hosts: hosts.into(), logins: Vec::new(), work };
        Ok::<_, Failure>(fleet.placement()?.map(|placement| fleet.assignments(&placement)))
    };
    let [first, second] = prices;
    let unpriced = chosen([None, None])?;
    assert_eq!([chosen(prices)?, chosen([second, first])?], [unpriced.clone(), unpriced], "{prices:?}");
    Ok(())
}

#[rstest]
#[case::three_that_fit_alone_and_not_together(
    [r#"{"cpus":3}"#; 3], "", None, &["app:shop/process:p0", "app:shop/process:p1", "app:shop/process:p2"],
        |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Capacity { resource: Resource::Cpu, needed, observed: Some(4000),
        .. } if needed.values().copied().collect::<Vec<_>>() == [3000, 3000])
)]
#[case::a_port_that_the_ingress_opens(
    [r#"{"port":80}"#, "{}", "{}"], r#","ingress":{"entrances":{"machine":"machine:web","addresses":["203.0.113.7"]}},"zone":{"cloudflare.zone":{"id":"zone:example.com"}},
        "routes":[{"target":"container:search"}],
        "containers":[{"id":"container:search","image":"busybox:1.37.0","port":8080}],"place":[{"workload":"app:shop/process:p0","on":"machine:web"}]"#,
    None, &[], |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Port { port, .. } if port.get() == 80)
)]
#[case::a_port_of_the_ingress_that_another_project_holds(
    [r#"{"port":3000}"#, "{}", "{}"], r#","ingress":{"entrances":{"machine":"machine:web","addresses":["203.0.113.7"]}},"zone":{"cloudflare.zone":{"id":"zone:example.com"}},
        "routes":[{"target":"app:shop/process:p0"}],"place":[{"workload":"app:shop/process:p0","on":"machine:web"}]"#,
    Some(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 80))), &[],
    |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Taken { machine, port, .. } if machine.as_ref() == "web" && port.get() == 80)
)]
fn conflicts_identify_competing_workloads_and_resource_shortages(
    #[case] processes: [&str; 3],
    #[case] fields: &str,
    #[case] listener: Option<SocketAddr>,
    #[case] joint: &[&str],
    #[case] is_shortage: fn(&PlacementConflict) -> bool,
) -> Result<(), Failure> {
    let processes = processes.iter().enumerate().map(|(index, process)| format!(r#""p{index}":{process}"#)).join(",");
    let shop = format!(r#"{{"id":"app:shop","source":{{"node":{{"path":"shop"}}}},"processes":{{{processes}}}}}"#);
    let document = decode(&backend("", &["box", "web"], &[shop], fields))?;
    let environment = target(&document)?;
    let mut evidence = observed(environment);
    evidence.machines.values_mut().for_each(|limits| (limits.cpus, limits.listeners) = (Some(4), listener.into_iter().collect()));
    let Err(PlanError::Conflicts(conflicts)) = changed(&document, environment, Change { chosen: Some(nebts!["app:shop".parse()?]), .. }, evidence) else { return Err(Failure::Missing("refusal")) };
    let together = conflicts.iter().filter_map(|conflict| if let PlacementConflict::Joint(workloads) = conflict { Some(workloads.iter().map(ToString::to_string)) } else { None });
    assert_eq!(together.flatten().collect::<Vec<_>>(), joint, "{conflicts:?}");
    assert!(conflicts.iter().any(is_shortage), "{conflicts:?}");
    Ok(())
}
