use core::cmp::Reverse;
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::SolveOptions;
use nonempty_collections::nebts;
use proptest::array::uniform3;
use proptest::bool::weighted;
use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy, any, prop_assert, prop_assert_eq};
use proptest::sample::select;
use proptest::{option, property_test};
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana::app::process::Cpus;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::project::{Document, DocumentError};
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{ServiceEngine, service_memory};
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::placement::{Placement, placed};
use zirbana_placement::scheduling::{Allocation, Compute, Evidence, FailureDomain, Limits, Passed, Price, Resource, Schedule};
use zirbana_placement::selection::Change;
use zirbana_placement::services::NativeNames;
use zirbana_placement_tests::{Backend, changed, deployed, observed, partly_read, solved};
use zirbana_project_tests::decode;

use crate::{Failure, app, backend};

// --- [VALUES] --------------------------------------------------------------------------

const LOG_BYTES: u64 = 50_000_000;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
struct Need {
    stated: u64,
    reserved: u64,
}

impl Need {
    const fn times(self, copies: u64) -> Self { Self { stated: self.stated * copies, reserved: self.reserved * copies } }

    const fn plus(self, other: Self) -> Self { Self { stated: self.stated + other.stated, reserved: self.reserved + other.reserved } }

    fn fits(self, read: Option<u64>) -> bool { read.map_or(self.stated == 0, |amount| self.reserved <= amount) }
}

#[derive(Debug, Clone)]
struct Work {
    demand: [u64; 3],
    port: Option<u16>,
    copies: Option<u16>,
    on: Vec<usize>,
    calls: Vec<usize>,
    running: Vec<usize>,
    limit: Option<u64>,
}

impl Work {
    fn needs(&self, is_new: bool) -> [Need; 4] {
        let [cpus, gibibytes, gpus] = self.demand;
        let kept = self.limit.map_or(gibibytes, |limit| if is_new { limit.max(gibibytes) } else { limit });
        let as_stated = |amount: u64| Need { stated: amount, reserved: amount };
        [as_stated(cpus), Need { stated: gibibytes, reserved: kept }, as_stated(gpus), Need { stated: 0, reserved: u64::from(is_new) }]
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
        let machines = (0..self.hosts.len()).map(|host| json!({"id": format!("machine:m{host}"), "capacity": {"ssh": {"host": format!("m{host}.example.net")}}}));
        let environment = json!({"id": "environment:production", "machines": machines.collect::<Vec<_>>(), "place": place.collect::<Vec<_>>()});
        decode(&json!({"schema": "<version>", "backend": "studio", "apps": apps.collect::<Vec<_>>(), "environments": [environment]}).to_string())
    }

    fn evidence(&self) -> Result<Evidence, Failure> {
        let machines = self.hosts.iter().enumerate().map(|(host, held)| Ok((format!("m{host}").parse()?, held.clone())));
        let running = self.work.iter().enumerate().map(|(index, work)| {
            let hosts = work.running.iter().enumerate().map(|(host, copies)| Ok((format!("m{host}").parse()?, *copies)));
            Ok((format!("app:a{index}/process:web").parse()?, hosts.collect::<Result<_, Failure>>()?))
        });
        let limited = self.work.iter().enumerate().filter_map(|(index, work)| Some((index, work.demand.map(|amount| u16::try_from(amount).ok().and_then(NonZero::new)), work.limit?)));
        let compute = limited.map(|(index, [cpus, _, gpus], limit)| Ok((format!("app:a{index}/process:web").parse()?, Compute { cpus: cpus.map(Cpus::from), memory: NonZero::new(limit << 30).map(Size), gpus, .. })));
        let (machines, running) = (machines.collect::<Result<_, Failure>>()?, running.collect::<Result<_, Failure>>()?);
        Ok(Evidence { machines, running, compute: compute.collect::<Result<_, Failure>>()?, ..Evidence::default() })
    }

    fn schedule(&self) -> Result<Schedule, Failure> {
        let document = self.document()?;
        let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
        Ok(placed(&document, environment, &NativeNames::default()).map_err(PlanError::Refused)?.schedule(&document, environment, Change::default(), self.evidence()?))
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
        (0..self.work.len()).filter(|index| !is_refused(index)).map(|index| (index, copies(index))).collect()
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

    fn overloaded(&self, placed: &BTreeMap<usize, Vec<usize>>) -> BTreeSet<usize> {
        let is_overloaded = |(host, held): &(usize, &Limits)| {
            let here = self.standing(placed).filter_map(|(work, copies, is_new)| Some((work, u64::try_from(*copies.get(*host)?).ok().filter(|count| *count > 0)?, is_new))).collect::<Vec<_>>();
            let needs = |new: bool, resource: usize| here.iter().filter(|(.., is_new)| *is_new == new).filter_map(|(work, count, _)| Some(work.needs(new).get(resource)?.times(*count))).fold(Need::default(), Need::plus);
            let short = capacity(held).into_iter().enumerate().any(|(resource, read)| !needs(true, resource).fits(read.map(|amount| amount.saturating_sub(needs(false, resource).reserved))));
            let clashing = here.iter().array_combinations().any(|[(left, _, first), (right, _, second)]| left.port.is_some() && left.port == right.port && (*first || *second));
            here.iter().any(|(.., is_new)| *is_new) && (!held.available || short || clashing)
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

    fn merit(&self, placed: &BTreeMap<usize, Vec<usize>>) -> (usize, usize, usize, Reverse<Decimal>) {
        let new = || self.standing(placed).filter(|(.., is_new)| *is_new).map(|(work, copies, _)| (work, copies));
        let used = |copies: &Vec<usize>| copies.iter().enumerate().filter(|(_, count)| **count > 0).map(|(host, _)| host).collect::<Vec<_>>();
        let kept = new().flat_map(|(work, copies)| iter::zip(&work.running, copies)).map(|(before, after)| before.min(after)).sum();
        let domains = new()
            .filter(|(_, copies)| copies.iter().sum::<usize>() > 1)
            .map(|(_, copies)| used(copies).into_iter().filter_map(|host| self.hosts.get(host)?.failure_domain.as_ref()).collect::<BTreeSet<_>>().len())
            .sum();
        let occupied = self.standing(placed).filter(|(.., is_new)| !is_new).flat_map(|(_, copies, _)| used(copies)).collect::<BTreeSet<_>>();
        let vacant = self.hosts.iter().enumerate().filter(|(host, held)| held.available && !occupied.contains(host)).map(|(host, held)| (host, held.cost.as_ref()));
        let is_comparable = vacant.clone().all(|(_, price)| price.is_some()) && vacant.clone().filter_map(|(_, price)| price).map(|price| &price.currency).all_equal();
        let bought = new().flat_map(|(_, copies)| used(copies)).collect::<BTreeSet<_>>();
        let cost = vacant.filter(|(host, _)| is_comparable && bought.contains(host)).filter_map(|(_, price)| price).map(|price| price.per_second).sum();
        (kept, domains, new().map(|(_, copies)| used(copies).len()).sum(), Reverse(cost))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn capacity(held: &Limits) -> [Option<u64>; 4] {
    [held.cpus.map(u64::from), held.memory_bytes.map(|bytes| bytes >> 30), held.gpus.map(u64::from), held.disk_bytes.map(|bytes| bytes / LOG_BYTES)]
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn hosts() -> impl Strategy<Value = Limits> {
    let priced = option::weighted(0.9, (select(vec!["EUR", "EUR", "EUR", "EUR", "EUR", "USD"]), 0_i64..=5));
    let amounts = (uniform3(option::weighted(0.9, 0_u32..=8)), option::weighted(0.8, 0_u64..=8));
    let parts = (weighted(0.9), amounts, option::of(select(vec!["fra1", "nyc3"])), priced);
    parts.prop_map(|(available, ([cpus, gibibytes, gpus], logs), location, price)| Limits {
        available,
        cpus,
        memory_bytes: gibibytes.map(|count| u64::from(count) << 30),
        gpus,
        disk_bytes: logs.map(|count| count * LOG_BYTES),
        failure_domain: location.map(|location| FailureDomain { provider: "aws".to_owned(), location: location.to_owned() }),
        cost: price.map(|(currency, rate)| Price { currency: currency.to_owned(), per_second: rate.into() }),
        ..Limits::default()
    })
}

fn fleets() -> impl Strategy<Value = (Fleet, Vec<Limits>)> {
    (1_usize..=3, 1_usize..=3).prop_flat_map(|(size, count)| {
        let (needs, publishes, replicas) = (uniform3(select(vec![0_u64, 0, 0, 1, 1, 2])), option::weighted(0.4, select(vec![3000_u16, 4000])), option::weighted(0.85, 1_u16..=3));
        let requested = (needs, publishes, replicas, vec(weighted(0.8), size), vec(any::<bool>(), count), vec(0_usize..=2, size), weighted(0.4), option::of(0_u64..=3));
        (vec(hosts(), size), vec(requested, count), vec(hosts(), size)).prop_map(move |(hosts, drawn, later)| {
            let calls = drawn.iter().enumerate().map(|(index, (_, _, _, _, calls, ..))| (0..index).filter(|called| calls.get(*called) == Some(&true)).collect::<Vec<_>>()).collect::<Vec<_>>();
            let work = drawn.into_iter().zip(&calls).enumerate().map(|(index, ((demand, port, copies, on, _, running, is_running, limit), called))| {
                let is_called = calls.iter().flatten().contains(&index);
                let running = if is_running && !is_called { running } else { vec![0; size] };
                let limit = limit.filter(|_| running.iter().any(|held| *held > 0));
                let on = on.iter().positions(|is_allowed| *is_allowed).collect::<Vec<_>>();
                Work {
                    demand,
                    port: port.or_else(|| is_called.then_some(5000)),
                    copies,
                    on: if on.is_empty() { (0..size).collect() } else { on },
                    calls: called.clone(),
                    running,
                    limit,
                }
            });
            (Fleet { hosts, work: work.collect() }, later)
        })
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn an_answer_keeps_every_limit_with_unread_amounts_taken_for_none_and_no_better_one_exists(#[strategy = fleets()] (fleet, _): (Fleet, Vec<Limits>)) {
    let placement = fleet.placement()?;
    let placed = placement.as_ref().map_or_default(|placement| fleet.placed(placement));
    let answers = fleet.answers(&placed.keys().copied().collect());
    prop_assert!(answers.contains(&placed), "{:?} breaks a limit", placed);
    prop_assert_eq!(Some(fleet.merit(&placed)), answers.iter().map(|other| fleet.merit(other)).max(), "merit of {:?}", placed);
    prop_assert_eq!(placement.and_then(|placement| placement.termination), None);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_machine_that_could_not_be_measured_refuses_what_a_team_states_and_nothing_the_engine_reserves(
    #[strategy = partly_read()] (backend, evidence): (Backend, Evidence),
    #[strategy = option::of(Just(Size(const { NonZero::new(2 << 30).unwrap() })))] memory: Option<Size>,
) {
    let Backend { mut document, environment } = backend;
    let stated = document.apps.first_mut().and_then(|app| Some((Address::from(&app.id), app.processes.get_mut("web")?))).map(|(app, web)| {
        web.memory = memory;
        app
    });
    let refused = match changed(&document, &environment, Change::default(), evidence.clone()) {
        Err(PlanError::Conflicts(conflicts)) => conflicts.into_iter().collect::<Vec<_>>(),
        placement => {
            let placement = placement?;
            let is_unread = |held: &Allocation<'_>| evidence.machines.get(held.machine.name()).is_some_and(|limits| limits.memory_bytes.is_none());
            let unread = placement.allocations().filter(is_unread).map(|held| held.workload.to_string()).collect::<BTreeSet<_>>();
            prop_assert!(memory.is_none() || stated.as_ref().is_none_or(|app| !unread.contains(&format!("{app}/process:web"))), "{:?} run where memory was not read", unread);
            placement.refused.into_values().flatten().collect()
        }
    };
    let states = |needed: &BTreeMap<Address, u128>| memory.is_some() && needed.keys().all(|workload| stated.as_ref().is_some_and(|app| app.contains(workload)));
    let is_wrong = |conflict: &&PlacementConflict| matches!(conflict, PlacementConflict::Capacity { needed, resource, observed, .. } if !states(needed) || *resource != Resource::Memory || observed.is_some());
    prop_assert_eq!(refused.iter().filter(is_wrong).collect::<Vec<_>>(), Vec::<&PlacementConflict>::new(), "with {:?}", evidence.machines);
    let is_connected = environment.machines.iter().all(|machine| evidence.addresses.contains_key(machine.id.name()));
    prop_assert!(refused.is_empty() || memory.is_some() || !is_connected, "{:?} with {:?}", refused, evidence.machines);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_running_service_keeps_its_memory_whether_its_machine_could_be_measured_or_not(#[strategy = partly_read()] (backend, evidence): (Backend, Evidence)) {
    let Backend { document, environment } = backend;
    let reserved = |placement: &Placement| placement.allocations().map(|held| (held.workload.clone(), held.compute.memory)).collect::<BTreeMap<_, _>>();
    let before = changed(&document, &environment, Change::default(), Evidence { addresses: observed(&environment).addresses, ..evidence.clone() })?;
    let after = changed(&document, &environment, Change::default(), deployed(&before, Evidence { addresses: observed(&environment).addresses, ..evidence }))?;
    prop_assert_eq!(reserved(&after), reserved(&before));
}

#[property_test]
fn an_app_is_refused_only_when_it_does_not_fit_beside_the_placed_ones(#[strategy = fleets()] (fleet, _): (Fleet, Vec<Limits>)) {
    let placed = fleet.placement()?.map_or_default(|placement| fleet.placed(&placement));
    let refused = (0..fleet.work.len()).filter(|index| !placed.contains_key(index));
    let fitting = refused.filter(|index| !fleet.answers(&fleet.with_calls(placed.keys().copied().chain([*index]))).is_empty()).collect::<Vec<_>>();
    prop_assert_eq!(fitting, Vec::<usize>::new(), "each of these fits beside {:?}", placed);
}

#[property_test]
fn a_placement_is_refused_on_each_machine_that_newer_evidence_shows_overloaded(#[strategy = fleets()] (fleet, later): (Fleet, Vec<Limits>)) {
    let Some(placement) = fleet.placement()? else { return Ok(()) };
    let (placed, document, changed) = (fleet.placed(&placement), fleet.document()?, Fleet { hosts: later, ..fleet });
    let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
    let refused = match placement.admit(&document, environment, &changed.evidence()?).1 {
        Err(PlanError::Conflicts(conflicts)) => conflicts.iter().filter_map(PlacementConflict::machine).map(ToString::to_string).collect(),
        admitted => admitted.map(|()| BTreeSet::new())?,
    };
    prop_assert_eq!(refused, changed.overloaded(&placed).into_iter().map(|host| format!("m{host}")).collect::<BTreeSet<_>>(), "machines that hold {:?}", placed);
}

#[property_test]
fn a_machine_is_eligible_for_the_copies_it_has_room_for_beside_what_the_app_calls(#[strategy = fleets()] (fleet, _): (Fleet, Vec<Limits>)) {
    let schedule = fleet.schedule()?;
    for (index, work) in fleet.work.iter().enumerate() {
        let eligible = schedule.eligibility(&format!("app:a{index}/process:web").parse::<Address>()?)?;
        for (host, held) in fleet.hosts.iter().enumerate() {
            let has_room_for = |copies: u64| iter::zip(capacity(held), work.needs(true)).all(|(read, need)| need.times(copies).fits(read));
            let is_allowed = held.available && work.on.contains(&host) && work.calls.iter().filter_map(|called| fleet.work.get(*called)).all(|called| called.on.contains(&host));
            let want = (1..=u64::from(work.copies.unwrap_or(1))).filter(|copies| is_allowed && has_room_for(*copies)).max();
            let got = eligible.get(&format!("machine:m{host}").parse::<Id<{ Kind::Machine }>>()?).and_then(|copies| u64::try_from(*copies.as_ref().ok()?.end()).ok());
            prop_assert_eq!(got, want, "copies of a{} on m{}: {:?}", index, host, eligible);
        }
    }
}

#[property_test]
fn a_search_cut_short_keeps_every_limit_and_says_what_it_left(#[strategy = fleets()] (fleet, _): (Fleet, Vec<Limits>), #[strategy = 0_u64..=6] nodes: u64) {
    let mut options = SolveOptions::default();
    options.node_limit = Some(nodes);
    let placement = match fleet.schedule()?.solve(options) {
        Err(PlanError::Conflicts(_) | PlanError::Interrupted { .. }) => return Ok(()),
        placement => placement?,
    };
    let placed = fleet.placed(&placement);
    let answers = fleet.answers(&placed.keys().copied().collect());
    prop_assert!(answers.contains(&placed), "{:?} breaks a limit", placed);
    let is_untried = placement.refused.values().flatten().any(|conflict| matches!(conflict, PlacementConflict::Untried(_)));
    let is_best = answers.iter().all(|other| fleet.merit(other) <= fleet.merit(&placed));
    prop_assert!(is_best || is_untried || placement.termination.is_some(), "{:?} passes for the best answer", placed);
}

#[property_test]
fn each_machine_passed_over_is_told_what_a_copy_there_would_lose(#[strategy = fleets()] (fleet, _): (Fleet, Vec<Limits>)) {
    let Some(placement) = fleet.placement()? else { return Ok(()) };
    let placed = fleet.placed(&placement);
    let (answers, merit) = (fleet.answers(&placed.keys().copied().collect()), fleet.merit(&placed));
    let goals = |(kept, domains, machines, _): (usize, usize, usize, Reverse<Decimal>)| (kept, domains, machines);
    for (index, copies) in &placed {
        let choice = placement.choices.get(&format!("app:a{index}/process:web").parse::<Address>()?).ok_or(Failure::Missing("choice"))?;
        let allowed = fleet.work.get(*index).into_iter().flat_map(|work| work.on.iter().copied());
        for host in allowed.filter(|host| copies.get(*host) == Some(&0)) {
            let after = |leaving: usize| copies.iter().enumerate().map(|(at, held)| held + usize::from(at == host) - usize::from(at == leaving)).collect::<Vec<_>>();
            let moves = copies.iter().positions(|held| *held > 0).map(|leaving| iter::chain(placed.clone(), [(*index, after(leaving))]).collect::<BTreeMap<_, _>>());
            let nearest = moves.filter(|moved| answers.contains(moved)).map(|moved| fleet.merit(&moved)).max();
            let passed = choice.passed.get(&format!("machine:m{host}").parse::<Id<{ Kind::Machine }>>()?);
            let is_true = match (passed, nearest) {
                (Some(Passed::Refused(_)), nearest) => nearest.is_none(),
                (Some(Passed::Fewer { .. }), Some(nearest)) => goals(nearest) < goals(merit),
                (Some(Passed::Costs(_) | Passed::Incomparable { .. }), Some(nearest)) => goals(nearest) == goals(merit),
                (Some(Passed::Equal), Some(nearest)) => nearest == merit,
                _ => false,
            };
            prop_assert!(is_true, "a{} on m{} beside {:?}: {:?}, where a copy moved there reaches {:?} of {:?}", index, host, placed, passed, nearest, merit);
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
        let fleet = Fleet { hosts: hosts.to_vec(), work: vec![Work { demand: [0; 3], port: None, copies: Some(1), on: vec![0, 1], calls: Vec::new(), running: vec![0, 0], limit: None }] };
        Ok::<_, Failure>(fleet.placement()?.map(|placement| fleet.placed(&placement)))
    };
    let [first, second] = prices;
    let unpriced = chosen([None, None])?;
    assert_eq!([chosen([first, second])?, chosen([second, first])?], [unpriced.clone(), unpriced], "{prices:?}");
    Ok(())
}

#[rstest]
#[case::three_that_fit_alone_and_not_together(
    [r#"{"cpus":3}"#; 3], "", &["app:shop/process:p0", "app:shop/process:p1", "app:shop/process:p2"], |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Capacity { resource: Resource::Cpu, needed, observed: Some(4000), .. } if needed.values().copied().collect::<Vec<_>>() == [3000, 3000])
)]
#[case::a_port_that_the_ingress_opens(
    [r#"{"port":80}"#, "{}", "{}"], r#","ingress":{"machine":"machine:web","addresses":["203.0.113.7"]},"zone":{"cloudflare.zone":{"id":"zone:example.com"}},"routes":[{"target":"container:search"}],
        "containers":[{"id":"container:search","image":"busybox:1.37.0","port":8080}],"place":[{"workload":"app:shop/process:p0","on":"machine:web"}]"#,
    &[], |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Port { port, .. } if port.get() == 80)
)]
fn a_refusal_names_who_does_not_fit_together_and_what_is_short(
    #[case] processes: [&str; 3],
    #[case] fields: &str,
    #[case] joint: &[&str],
    #[case] is_shortage: fn(&PlacementConflict) -> bool,
) -> Result<(), Failure> {
    let processes = processes.iter().enumerate().map(|(index, process)| format!(r#""p{index}":{process}"#)).join(",");
    let shop = format!(r#"{{"id":"app:shop","source":{{"node":{{"path":"shop"}}}},"processes":{{{processes}}}}}"#);
    let document = decode(&backend("", &["box", "web"], &[shop], fields))?;
    let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
    let mut evidence = observed(environment);
    evidence.machines.values_mut().for_each(|limits| limits.cpus = Some(4));
    let Err(PlanError::Conflicts(conflicts)) = changed(&document, environment, Change { chosen: Some(nebts!["app:shop".parse()?]), .. }, evidence) else { return Err(Failure::Missing("refusal")) };
    let together = conflicts.iter().filter_map(|conflict| if let PlacementConflict::Joint(workloads) = conflict { Some(workloads.iter().map(ToString::to_string)) } else { None });
    assert_eq!(together.flatten().collect::<Vec<_>>(), joint, "{conflicts:?}");
    assert!(conflicts.iter().any(is_shortage), "{conflicts:?}");
    Ok(())
}

#[rstest]
#[case::all_of_it(0, None)]
#[case::one_byte_short(1, Some(Resource::Memory))]
fn a_service_needs_a_measured_machine_to_hold_what_it_reserves(#[case] short_by: u64, #[case] short: Option<Resource>) -> Result<(), Failure> {
    let document = decode(&backend("", &["box"], &[app("shop", r#""sessions":{"cache":{}}"#)], ""))?;
    let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
    let Size(reserved) = service_memory(ServiceKind::Resource(ResourceKind::Cache), ServiceEngine::Valkey).ok_or(Failure::Missing("the memory of a cache"))?;
    let mut evidence = observed(environment);
    evidence.machines.values_mut().for_each(|limits| limits.memory_bytes = Some(reserved.get() - short_by));
    let found = match solved(&document, environment, evidence) {
        Err(PlanError::Conflicts(conflicts)) => conflicts.into_iter().find_map(|conflict| if let PlacementConflict::Capacity { resource, .. } = conflict { Some(resource) } else { None }),
        placement => placement.map(|_| None)?,
    };
    assert_eq!(found, short);
    Ok(())
}
