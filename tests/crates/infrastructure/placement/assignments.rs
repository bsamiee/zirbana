use core::cmp::Reverse;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::SolveOptions;
use proptest::array::uniform3;
use proptest::bool::weighted;
use proptest::collection::vec;
use proptest::option;
use proptest::prelude::{Strategy, any, prop_assert, prop_assert_eq};
use proptest::property_test;
use proptest::sample::select;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::json;
use zirbana::project::{Document, DocumentError};
use zirbana::reference::{Address, Id, Kind};
use zirbana_placement::PlanError;
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::placement::placed;
use zirbana_placement::scheduling::{Evidence, FailureDomain, Limits, Price};
use zirbana_placement::selection::Change;
use zirbana_placement::services::NativeNames;
use zirbana_placement_tests::solved;
use zirbana_project_tests::decode;

use crate::Failure;

// --- [TYPES] ---------------------------------------------------------------------------

type Copies = Vec<usize>;

#[derive(Debug, Clone)]
struct Host {
    is_available: bool,
    capacity: [Option<u64>; 3],
    domain: Option<&'static str>,
    price: Option<(&'static str, i64)>,
}

impl Host {
    fn limits(&self) -> Limits {
        let [cpus, gibibytes, gpus] = self.capacity;
        Limits {
            available: self.is_available,
            cpus: cpus.and_then(|count| count.try_into().ok()),
            memory_bytes: gibibytes.map(|count| count << 30),
            gpus: gpus.and_then(|count| count.try_into().ok()),
            disk_bytes: Some(1 << 40),
            failure_domain: self.domain.map(|location| FailureDomain { provider: "aws".to_owned(), location: location.to_owned() }),
            cost: self.price.map(|(currency, rate)| Price { currency: currency.to_owned(), per_second: Decimal::from(rate) }),
            ..Limits::default()
        }
    }
}

#[derive(Debug, Clone)]
struct Work {
    demand: [u64; 3],
    port: Option<u16>,
    copies: Option<u16>,
    on: Vec<usize>,
    calls: Vec<usize>,
    running: Copies,
}

impl Work {
    fn choices(&self, hosts: usize) -> Vec<Copies> {
        let spread = |chosen: Vec<usize>| (0..hosts).map(|host| chosen.iter().filter(|held| **held == host).count()).collect();
        match self.copies {
            None => vec![spread(self.on.clone())],
            Some(count) => self.on.iter().copied().combinations_with_replacement(count.into()).map(spread).collect(),
        }
    }
}

#[derive(Debug, Clone)]
struct Fleet {
    hosts: Vec<Host>,
    work: Vec<Work>,
}

impl Fleet {
    fn document(&self) -> Result<Document, DocumentError> {
        let apps = self.work.iter().enumerate().map(|(index, work)| {
            let [cpus, gibibytes, gpus] = work.demand;
            let web = [("port", work.port.map(|port| json!(port))), ("cpus", (cpus > 0).then(|| json!(cpus))), ("memory", (gibibytes > 0).then(|| json!(format!("{gibibytes}GiB")))), ("gpus", (gpus > 0).then(|| json!(gpus)))];
            let web = web.into_iter().filter_map(|(field, value)| Some((field, value?))).collect::<BTreeMap<_, _>>();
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
        let machines = self.hosts.iter().enumerate().map(|(host, held)| Ok((format!("m{host}").parse()?, held.limits())));
        let running = self.work.iter().enumerate().map(|(index, work)| {
            let hosts = work.running.iter().enumerate().map(|(host, copies)| Ok((format!("m{host}").parse()?, *copies)));
            Ok((format!("app:a{index}/process:web").parse()?, hosts.collect::<Result<_, Failure>>()?))
        });
        Ok(Evidence { machines: machines.collect::<Result<_, Failure>>()?, running: running.collect::<Result<_, Failure>>()?, ..Evidence::default() })
    }

    fn with_calls(&self, chosen: impl IntoIterator<Item = usize>) -> BTreeSet<usize> {
        let mut closed = chosen.into_iter().collect::<BTreeSet<_>>();
        while let Some(called) = closed.iter().filter_map(|index| self.work.get(*index)).flat_map(|work| &work.calls).copied().find(|called| !closed.contains(called)) {
            closed.insert(called);
        }
        closed
    }

    fn standing<'fleet>(&'fleet self, placed: &'fleet BTreeMap<usize, Copies>) -> impl Iterator<Item = (&'fleet Work, &'fleet Copies, bool)> + Clone {
        self.work.iter().enumerate().map(|(index, work)| placed.get(&index).map_or((work, &work.running, false), |copies| (work, copies, true)))
    }

    fn overloaded(&self, placed: &BTreeMap<usize, Copies>) -> BTreeSet<usize> {
        let is_overloaded = |(host, held): &(usize, &Host)| {
            let here = self.standing(placed).filter_map(|(work, copies, is_new)| Some((work, u64::try_from(*copies.get(*host)?).ok().filter(|count| *count > 0)?, is_new))).collect::<Vec<_>>();
            let needed = |new: bool, resource: usize| here.iter().filter(|(.., is_new)| *is_new == new).filter_map(|(work, count, _)| Some(work.demand.get(resource)? * count)).sum::<u64>();
            let short = held.capacity.iter().enumerate().any(|(resource, capacity)| needed(true, resource) > 0 && capacity.unwrap_or(0).saturating_sub(needed(false, resource)) < needed(true, resource));
            let clashing = here.iter().array_combinations().any(|[(left, _, first), (right, _, second)]| left.port.is_some() && left.port == right.port && (*first || *second));
            here.iter().any(|(.., is_new)| *is_new) && (!held.is_available || short || clashing)
        };
        self.hosts.iter().enumerate().filter(is_overloaded).map(|(host, _)| host).collect()
    }

    fn is_connected(&self, placed: &BTreeMap<usize, Copies>) -> bool {
        self.standing(placed).all(|(work, copies, is_new)| {
            let reaches = |target: &Copies| iter::zip(copies, target).all(|(calling, called)| *calling == 0 || *called > 0);
            work.calls.iter().all(|called| placed.get(called).map_or(!is_new, reaches))
        })
    }

    fn answers(&self, chosen: &BTreeSet<usize>) -> Vec<BTreeMap<usize, Copies>> {
        let choices = chosen.iter().filter_map(|index| Some(self.work.get(*index)?.choices(self.hosts.len())));
        let all = choices.multi_cartesian_product().map(|copies| chosen.iter().copied().zip(copies).collect());
        all.filter(|placed| self.overloaded(placed).is_empty() && self.is_connected(placed)).collect()
    }

    fn merit(&self, placed: &BTreeMap<usize, Copies>) -> (usize, usize, usize, Reverse<i64>) {
        let new = || self.standing(placed).filter(|(.., is_new)| *is_new).map(|(work, copies, _)| (work, copies));
        let used = |copies: &Copies| copies.iter().enumerate().filter(|(_, count)| **count > 0).map(|(host, _)| host).collect::<Vec<_>>();
        let kept = new().flat_map(|(work, copies)| iter::zip(&work.running, copies)).map(|(before, after)| before.min(after)).sum();
        let domains = new().filter(|(_, copies)| copies.iter().sum::<usize>() > 1).map(|(_, copies)| used(copies).into_iter().filter_map(|host| self.hosts.get(host)?.domain).unique().count()).sum();
        let occupied = self.standing(placed).filter(|(.., is_new)| !is_new).flat_map(|(_, copies, _)| used(copies)).collect::<BTreeSet<_>>();
        let vacant = self.hosts.iter().enumerate().filter(|(host, held)| held.is_available && !occupied.contains(host)).map(|(host, held)| (host, held.price));
        let is_comparable = vacant.clone().all(|(_, price)| price.is_some()) && vacant.clone().filter_map(|(_, price)| price).map(|(currency, _)| currency).all_equal();
        let bought = new().flat_map(|(_, copies)| used(copies)).collect::<BTreeSet<_>>();
        let cost = vacant.filter(|(host, _)| is_comparable && bought.contains(host)).filter_map(|(_, price)| price).map(|(_, rate)| rate).sum();
        (kept, domains, new().map(|(_, copies)| used(copies).len()).sum(), Reverse(cost))
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn hosts() -> impl Strategy<Value = Host> {
    let priced = option::weighted(0.9, (select(vec!["EUR", "EUR", "EUR", "EUR", "EUR", "USD"]), 0_i64..=5));
    let parts = (weighted(0.9), uniform3(option::weighted(0.95, 0_u64..=8)), option::of(select(vec!["fra1", "nyc3"])), priced);
    parts.prop_map(|(is_available, capacity, domain, price)| Host { is_available, capacity, domain, price })
}

fn fleets() -> impl Strategy<Value = (Fleet, Vec<Host>)> {
    (1_usize..=3, 1_usize..=3).prop_flat_map(|(size, count)| {
        let requested = (uniform3(select(vec![0_u64, 0, 0, 1, 1, 2])), option::weighted(0.4, select(vec![3000_u16, 4000])), option::weighted(0.85, 1_u16..=3), vec(weighted(0.8), size), vec(any::<bool>(), count), vec(0_usize..=2, size), weighted(0.4));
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
fn an_answer_keeps_every_limit_and_no_better_one_exists(#[strategy = fleets()] (fleet, later): (Fleet, Vec<Host>)) {
    let document = fleet.document()?;
    let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
    let schedule = placed(&document, environment, &NativeNames::default()).map_err(PlanError::Refused)?.schedule(&document, environment, Change::default(), fleet.evidence()?);
    let best = |chosen: &BTreeSet<usize>| fleet.answers(chosen).iter().map(|placed| fleet.merit(placed)).max();

    match schedule.solve(SolveOptions::default()) {
        Err(PlanError::Conflicts(_)) => {
            let fitting = (0..fleet.work.len()).filter(|index| best(&fleet.with_calls([*index])).is_some()).collect::<Vec<_>>();
            prop_assert_eq!(fitting, Vec::<usize>::new(), "each of these fits alone");
        }
        placement => {
            let placement = placement?;
            let is_refused = |index: usize| placement.refused.keys().any(|address| address.to_string() == format!("app:a{index}"));
            let (refused, accepted): (Vec<_>, Vec<_>) = (0..fleet.work.len()).partition(|index| is_refused(*index));
            let chosen = fleet.with_calls(accepted);
            let copies = |index: usize| (0..fleet.hosts.len()).map(move |host| (format!("app:a{index}/process:web"), format!("machine:m{host}")));
            let on = placement.allocations().map(|allocation| ((allocation.workload.to_string(), allocation.machine.to_string()), allocation.copies)).collect::<BTreeMap<_, _>>();
            let got = chosen.iter().map(|&index| (index, copies(index).map(|at| on.get(&at).copied().unwrap_or(0)).collect::<Copies>())).collect::<BTreeMap<_, _>>();
            let answers = fleet.answers(&chosen);
            prop_assert!(answers.contains(&got), "{:?} breaks a limit", got);
            prop_assert_eq!(Some(fleet.merit(&got)), answers.iter().map(|placed| fleet.merit(placed)).max(), "merit of {:?}", got);
            let fitting = refused.into_iter().filter(|index| best(&fleet.with_calls(chosen.iter().copied().chain([*index]))).is_some()).collect::<Vec<_>>();
            prop_assert_eq!((fitting, placement.termination), (Vec::<usize>::new(), None), "each of these fits beside {:?}", chosen);

            let changed = Fleet { hosts: later, ..fleet.clone() };
            let overloaded = changed.overloaded(&got).into_iter().map(|host| format!("m{host}")).collect::<BTreeSet<_>>();
            let refusals = match placement.admit(&document, environment, &changed.evidence()?).1 {
                Err(PlanError::Conflicts(conflicts)) => conflicts.iter().filter_map(PlacementConflict::machine).map(ToString::to_string).collect(),
                admitted => admitted.map(|()| BTreeSet::new())?,
            };
            prop_assert_eq!(refusals, overloaded, "machines that no longer hold {:?}", got);
        }
    }
    let answers = fleet.answers(&(0..fleet.work.len()).collect());
    for index in 0..fleet.work.len() {
        let eligible = schedule.eligibility(&format!("app:a{index}/process:web").parse::<Address>()?)?;
        let is_eligible = |host: usize, copies: usize| match eligible.get(&format!("machine:m{host}").parse::<Id<{ Kind::Machine }>>()?) {
            Some(Ok(range)) => Ok::<_, Failure>(range.contains(&copies)),
            Some(Err(_)) | None => Ok(copies == 0),
        };
        let used = answers.iter().filter_map(|placed| placed.get(&index)).flat_map(|copies| copies.iter().copied().enumerate()).unique();
        let missed = used.map(|(host, copies)| Ok(((host, copies), is_eligible(host, copies)?))).filter_ok(|(_, is_eligible)| !is_eligible).collect::<Result<Vec<_>, Failure>>()?;
        prop_assert_eq!(missed, Vec::<((usize, usize), bool)>::new(), "copies of a{} that fit and count as ineligible: {:?}", index, eligible);
    }
}

#[rstest]
#[case::unknown_beside_a_known_one([None, Some(("EUR", 1))])]
#[case::of_two_currencies([Some(("EUR", 1)), Some(("USD", 2))])]
fn a_price_that_cannot_be_compared_decides_nothing(#[case] prices: [Option<(&'static str, i64)>; 2]) -> Result<(), Failure> {
    let chosen = |stated: [Option<(&'static str, i64)>; 2]| {
        let hosts = stated.map(|price| Host { is_available: true, capacity: [Some(1); 3], domain: None, price });
        let fleet = Fleet { hosts: hosts.to_vec(), work: vec![Work { demand: [1, 0, 0], port: None, copies: Some(1), on: vec![0, 1], calls: Vec::new(), running: vec![0, 0] }] };
        let document = fleet.document()?;
        let placement = solved(&document, document.environments.first().ok_or(Failure::Missing("environment"))?, fleet.evidence()?)?;
        Ok::<_, Failure>(placement.processes.iter().flat_map(|run| run.on.keys().into_iter().map(ToString::to_string)).collect::<Vec<_>>())
    };
    let [first, second] = prices;
    let unpriced = chosen([None, None])?;
    assert_eq!([chosen([first, second])?, chosen([second, first])?], [unpriced.clone(), unpriced], "{prices:?}");
    Ok(())
}
