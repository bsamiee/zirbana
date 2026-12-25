use core::cmp::Reverse;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::SolveOptions;
use nonempty_collections::nebts;
use proptest::array::uniform3;
use proptest::bool::weighted;
use proptest::collection::vec;
use proptest::prelude::{Strategy, any, prop_assert, prop_assert_eq};
use proptest::sample::select;
use proptest::{option, property_test};
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana::project::{Document, DocumentError};
use zirbana::reference::{Address, Id, Kind};
use zirbana_placement::PlanError;
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::placement::{Placement, placed};
use zirbana_placement::scheduling::{Evidence, FailureDomain, Limits, Passed, Price, Resource, Schedule};
use zirbana_placement::selection::Change;
use zirbana_placement::services::NativeNames;
use zirbana_placement_tests::{changed, observed, solved};
use zirbana_project_tests::decode;

use crate::{Failure, backend};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Work {
    demand: [u64; 3],
    port: Option<u16>,
    copies: Option<u16>,
    on: Vec<usize>,
    calls: Vec<usize>,
    running: Vec<usize>,
}

impl Work {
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
        Ok(Evidence { machines: machines.collect::<Result<_, Failure>>()?, running: running.collect::<Result<_, Failure>>()?, ..Evidence::default() })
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
            let needed = |new: bool, resource: usize| here.iter().filter(|(.., is_new)| *is_new == new).filter_map(|(work, count, _)| Some(work.demand.get(resource)? * count)).sum::<u64>();
            let short = capacity(held).into_iter().enumerate().any(|(resource, capacity)| needed(true, resource) > capacity.unwrap_or(0).saturating_sub(needed(false, resource)));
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

fn capacity(held: &Limits) -> [Option<u64>; 3] { [held.cpus.map(u64::from), held.memory_bytes.map(|bytes| bytes >> 30), held.gpus.map(u64::from)] }

// --- [FIXTURES] ------------------------------------------------------------------------

fn hosts() -> impl Strategy<Value = Limits> {
    let priced = option::weighted(0.9, (select(vec!["EUR", "EUR", "EUR", "EUR", "EUR", "USD"]), 0_i64..=5));
    let parts = (weighted(0.9), uniform3(option::weighted(0.95, 0_u32..=8)), option::of(select(vec!["fra1", "nyc3"])), priced);
    parts.prop_map(|(available, [cpus, gibibytes, gpus], location, price)| Limits {
        available,
        cpus,
        memory_bytes: gibibytes.map(|count| u64::from(count) << 30),
        gpus,
        disk_bytes: Some(1 << 40),
        failure_domain: location.map(|location| FailureDomain { provider: "aws".to_owned(), location: location.to_owned() }),
        cost: price.map(|(currency, rate)| Price { currency: currency.to_owned(), per_second: rate.into() }),
        ..Limits::default()
    })
}

fn fleets() -> impl Strategy<Value = (Fleet, Vec<Limits>)> {
    (1_usize..=3, 1_usize..=3).prop_flat_map(|(size, count)| {
        let (needs, publishes, replicas) = (uniform3(select(vec![0_u64, 0, 0, 1, 1, 2])), option::weighted(0.4, select(vec![3000_u16, 4000])), option::weighted(0.85, 1_u16..=3));
        let requested = (needs, publishes, replicas, vec(weighted(0.8), size), vec(any::<bool>(), count), vec(0_usize..=2, size), weighted(0.4));
        (vec(hosts(), size), vec(requested, count), vec(hosts(), size)).prop_map(move |(hosts, drawn, later)| {
            let calls = drawn.iter().enumerate().map(|(index, (_, _, _, _, calls, ..))| (0..index).filter(|called| calls.get(*called) == Some(&true)).collect::<Vec<_>>()).collect::<Vec<_>>();
            let work = drawn.into_iter().zip(&calls).enumerate().map(|(index, ((demand, port, copies, on, _, running, is_running), called))| {
                let is_called = calls.iter().flatten().contains(&index);
                let on = on.iter().positions(|is_allowed| *is_allowed).collect::<Vec<_>>();
                Work {
                    demand,
                    port: port.or_else(|| is_called.then_some(5000)),
                    copies,
                    on: if on.is_empty() { (0..size).collect() } else { on },
                    calls: called.clone(),
                    running: if is_running && !is_called { running } else { vec![0; size] },
                }
            });
            (Fleet { hosts, work: work.collect() }, later)
        })
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn an_answer_keeps_every_limit_and_no_better_one_exists(#[strategy = fleets()] (fleet, _): (Fleet, Vec<Limits>)) {
    let placement = fleet.placement()?;
    let placed = placement.as_ref().map_or_default(|placement| fleet.placed(placement));
    let answers = fleet.answers(&placed.keys().copied().collect());
    prop_assert!(answers.contains(&placed), "{:?} breaks a limit", placed);
    prop_assert_eq!(Some(fleet.merit(&placed)), answers.iter().map(|other| fleet.merit(other)).max(), "merit of {:?}", placed);
    prop_assert_eq!(placement.and_then(|placement| placement.termination), None);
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
            let has_room = |copies: u64| iter::zip(capacity(held), work.demand).all(|(capacity, demand)| demand * copies <= capacity.unwrap_or(0));
            let is_allowed = held.available && work.on.contains(&host) && work.calls.iter().filter_map(|called| fleet.work.get(*called)).all(|called| called.on.contains(&host));
            let want = (1..=u64::from(work.copies.unwrap_or(1))).filter(|copies| is_allowed && has_room(*copies)).max();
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
        let hosts = stated.map(|price| Limits { available: true, disk_bytes: Some(1 << 40), cost: price.map(cost), ..Limits::default() });
        let fleet = Fleet { hosts: hosts.to_vec(), work: vec![Work { demand: [0; 3], port: None, copies: Some(1), on: vec![0, 1], calls: Vec::new(), running: vec![0, 0] }] };
        Ok::<_, Failure>(fleet.placement()?.map(|placement| fleet.placed(&placement)))
    };
    let [first, second] = prices;
    let unpriced = chosen([None, None])?;
    assert_eq!([chosen([first, second])?, chosen([second, first])?], [unpriced.clone(), unpriced], "{prices:?}");
    Ok(())
}

#[rstest]
#[case::three_that_fit_alone_and_not_together(
    [r#"{"cpus":3}"#; 3], "", &["app:shop/process:p0", "app:shop/process:p1", "app:shop/process:p2"], |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Capacity { resource: Resource::Cpu, needed, observed: Some(4), .. } if needed.values().copied().collect::<Vec<_>>() == [3, 3])
)]
#[case::a_port_that_the_ingress_opens(
    [r#"{"port":80}"#, "{}", "{}"], r#","ingress":{"machine":"machine:web"},"zone":{"cloudflare.zone":{"id":"zone:example.com"}},"routes":[{"target":"container:search"}],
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
<<<<<<< HEAD
    Ok(())
}

#[rstest]
#[case::logs_on_an_unread_disk("", |limits: Limits| Limits { disk_bytes: None, ..limits }, None)]
#[case::logs_on_a_disk_with_less_than_one_file("", |limits: Limits| Limits { disk_bytes: Some(1_000_000), ..limits }, Some((Resource::Disk, Some(1_000_000))))]
#[case::a_cache_on_unread_memory(r#","resources":{"sessions":{"cache":{}}}"#, |limits: Limits| Limits { memory_bytes: None, ..limits }, None)]
#[case::a_cache_on_less_memory_than_it_gets(r#","resources":{"sessions":{"cache":{}}}"#, |limits: Limits| Limits { memory_bytes: Some(1 << 20), ..limits }, Some((Resource::Memory, Some(1 << 20))))]
#[case::stated_memory_on_unread_memory(r#","processes":{"web":{"memory":"1GiB"}}"#, |limits: Limits| Limits { memory_bytes: None, ..limits }, Some((Resource::Memory, None)))]
#[case::stated_processors_on_unread_processors(r#","processes":{"web":{"cpus":1}}"#, |limits: Limits| Limits { cpus: None, ..limits }, Some((Resource::Cpu, None)))]
#[case::a_stated_accelerator_on_unread_accelerators(r#","processes":{"web":{"gpus":1}}"#, |limits: Limits| Limits { gpus: None, ..limits }, Some((Resource::Gpu, None)))]
fn an_unread_amount_refuses_what_a_definition_states_and_nothing_the_engine_estimates(
    #[case] stated: &str,
    #[case] read: fn(Limits) -> Limits,
    #[case] short: Option<(Resource, Option<u64>)>,
) -> Result<(), Failure> {
    let app = format!(r#"{{"id":"app:shop","source":{{"node":{{"path":"shop"}}}}{stated}}}"#);
    let answer = |machines: &[&str]| {
        let document = decode(&backend("", machines, std::slice::from_ref(&app), ""))?;
        let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
        let mut evidence = observed(environment);
        evidence.machines.entry("near".parse()?).and_modify(|limits| *limits = read(limits.clone()));
        Ok::<_, Failure>(solved(&document, environment, evidence))
    };
    let found = match answer(&["near"])? {
        Ok(_) => Vec::new(),
        Err(PlanError::Conflicts(conflicts)) => conflicts.iter().filter_map(|conflict| if let PlacementConflict::Capacity { resource, observed, .. } = conflict { Some((*resource, *observed)) } else { None }).collect(),
        Err(error) => return Err(error.into()),
    };
    assert_eq!(found, Vec::from_iter(short), "{stated}");
    let beside = answer(&["near", "measured"])??;
    let on = beside.allocations().map(|allocation| allocation.machine.name().as_ref()).collect::<BTreeSet<_>>();
    assert!(short.is_none() || on == BTreeSet::from(["measured"]), "beside a measured machine: {on:?}");
||||||| 98cccb77f
=======
    Ok(())
}

#[rstest]
#[case::logs_on_an_unread_disk("", |limits: Limits| Limits { disk_bytes: None, ..limits }, None)]
#[case::logs_on_a_disk_with_less_than_one_file("", |limits: Limits| Limits { disk_bytes: Some(1_000_000), ..limits }, Some((Resource::Disk, Some(1_000_000))))]
#[case::a_cache_on_unread_memory(r#","resources":{"sessions":{"cache":{}}}"#, |limits: Limits| Limits { memory_bytes: None, ..limits }, None)]
#[case::a_cache_on_less_memory_than_it_gets(r#","resources":{"sessions":{"cache":{}}}"#, |limits: Limits| Limits { memory_bytes: Some(1 << 20), ..limits }, Some((Resource::Memory, Some(1 << 20))))]
#[case::stated_memory_on_unread_memory(r#","processes":{"web":{"memory":"1GiB"}}"#, |limits: Limits| Limits { memory_bytes: None, ..limits }, Some((Resource::Memory, None)))]
#[case::stated_processors_on_unread_processors(r#","processes":{"web":{"cpus":1}}"#, |limits: Limits| Limits { cpus: None, ..limits }, Some((Resource::Cpu, None)))]
#[case::a_stated_accelerator_on_unread_accelerators(r#","processes":{"web":{"gpus":1}}"#, |limits: Limits| Limits { gpus: None, ..limits }, Some((Resource::Gpu, None)))]
fn an_unread_amount_refuses_what_a_definition_states_and_nothing_the_engine_estimates(
    #[case] stated: &str,
    #[case] read: fn(Limits) -> Limits,
    #[case] short: Option<(Resource, Option<u64>)>,
) -> Result<(), Failure> {
    let app = format!(r#"{{"id":"app:shop","source":{{"node":{{"path":"shop"}}}}{stated}}}"#);
    let answer = |machines: &[&str]| {
        let document = decode(&backend("", machines, core::slice::from_ref(&app), ""))?;
        let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
        let mut evidence = observed(environment);
        evidence.machines.entry("near".parse()?).and_modify(|limits| *limits = read(limits.clone()));
        Ok::<_, Failure>(solved(&document, environment, evidence))
    };
    let found = match answer(&["near"])? {
        Ok(_) => Vec::new(),
        Err(PlanError::Conflicts(conflicts)) => conflicts.iter().filter_map(|conflict| if let PlacementConflict::Capacity { resource, observed, .. } = conflict { Some((*resource, *observed)) } else { None }).collect(),
        Err(error) => return Err(error.into()),
    };
    assert_eq!(found, Vec::from_iter(short), "{stated}");
    let beside = answer(&["near", "measured"])??;
    let on = beside.allocations().map(|allocation| allocation.machine.name().as_ref()).collect::<BTreeSet<_>>();
    assert!(short.is_none() || on == BTreeSet::from(["measured"]), "beside a measured machine: {on:?}");
>>>>>>> t3/deep-placement-landing
    Ok(())
}
