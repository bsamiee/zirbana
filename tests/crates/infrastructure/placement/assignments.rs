use core::cmp::Reverse;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::ops::RangeInclusive;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::NEBTreeSet;
use proptest::array::{uniform2, uniform3};
use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy, prop_assert, prop_assert_eq, prop_oneof};
use proptest::sample::{select, subsequence};
use proptest::{bool::weighted, option, property_test};
use rstest::rstest;
use rust_decimal::Decimal;
use zirbana::hosting::{ComputeTargets, Place, Replicas, ResourceKind};
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::{literal, machine::MachineReference};
use zirbana_costs::rates::{Cost, Currency};
use zirbana_declarations::digitalocean::droplet;
use zirbana_declarations::{Backend, ContainerRun, MachineConnection, Process, ProcessRun, RouteTarget};
use zirbana_declarations::{app, cloudflare, container, entrance, environment, ingress, machine, node, place, route};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::inventory::{Availability, Compute, Evidence, FailureDomain, Limits, Resource, Workload};
use zirbana_placement::placement::Placement;
use zirbana_placement::scheduling::{Goal, Passed, SearchLimits};
use zirbana_placement::{MachineConflict, PlacementConflict, PlanError, UnsuitableReason};
use zirbana_placement_tests::{backends, scheduled};

use crate::{Failure, Fleet, copies, hourly, of_machine, on, production, program, refusals, server, studio, web};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Program {
    demand: [u32; 3],
    copies: Option<u16>,
    machines: Vec<&'static str>,
    running: Assignment,
    is_chosen: bool,
}

impl Program {
    fn rule(&self, app: &Name) -> Place {
        let [cpus, gibibytes, gpus] = self.demand;
        let machines = self.machines.iter().map(|machine| MachineReference::Machine(literal!(Id<Machine>, machine))).collect();
        Place {
            workload: Segment::App(app.clone()).into(),
            on: NEBTreeSet::try_from_set(machines).map(ComputeTargets::Machines),
            replicas: self.copies.and_then(NonZero::new).map_or(Replicas::Each, Replicas::Count),
            cpus: Cpus::from_thousandths(cpus * 1_000),
            memory: NonZero::new(u64::from(gibibytes) << 30).map(Size),
            gpus: u16::try_from(gpus).ok().and_then(NonZero::new),
            ..
        }
    }
}

#[derive(Debug, Clone)]
struct Packing {
    machines: BTreeMap<Name, Limits>,
    programs: BTreeMap<Name, Program>,
}

impl Packing {
    fn fleet(&self) -> Result<Fleet, Failure> {
        let machines = self.machines.keys().map(|name| server(name.as_ref()));
        let mut fleet = Fleet::new(&studio(environment("production").machines(machines)).apps(self.programs.keys().map(|name| program(name.as_ref(), Process::new()))))?;
        fleet.environment.place = self.programs.iter().map(|(app, program)| program.rule(app)).collect();
        let fleet = self.machines.iter().fold(fleet, |fleet, (machine, limits)| fleet.with(machine.as_ref(), |observed| observed.clone_from(limits)));
        let running = self.programs.iter().filter(|(_, program)| program.running.copies() > 0);
        Ok(running.fold(fleet, |fleet, (app, program)| fleet.running(web(app.as_ref()), program.running.clone())))
    }

    fn change(&self) -> Option<NEBTreeSet<Address>> {
        let chosen = self.programs.iter().filter(|(_, program)| program.is_chosen).map(|(app, _)| Segment::App(app.clone()).into());
        NEBTreeSet::try_from_set(chosen.collect())
    }

    fn chosen(&self) -> BTreeSet<Name> {
        let is_whole = self.programs.values().all(|program| !program.is_chosen);
        self.programs.iter().filter(|(_, program)| is_whole || program.is_chosen).map(|(app, _)| app.clone()).collect()
    }

    fn placed(&self, outcome: Result<Placement, PlanError>) -> Result<BTreeMap<Name, Assignment>, PlanError> {
        match outcome {
            Err(PlanError::Conflicts(_)) => Ok(BTreeMap::new()),
            placement => {
                let placement = placement?;
                let placed = self.chosen().into_iter().filter(|app| !placement.refused.contains_key(&Address::from(Segment::App(app.clone()))));
                Ok(placed.map(|app| (app.clone(), copies(&placement, app.as_ref()))).collect())
            }
        }
    }

    fn most(&self, machine: &Name, program: &Program) -> usize {
        self.machines.get(machine).map_or(0, |limits| match limits.availability {
            Availability::Active => usize::MAX,
            Availability::Cordoned | Availability::Retiring => program.running.on(&literal!(Id<Machine>, machine.as_ref()).into()).map_or(0, NonZero::get),
            Availability::Absent | Availability::Unordered | Availability::Ordered | Availability::Lost | Availability::Unreachable => 0,
        })
    }

    fn choices(&self, program: &Program) -> Vec<Assignment> {
        let spread = |machines: Vec<&str>| on(&machines.into_iter().map(|machine| (machine, 1)).collect_vec());
        let is_counted = |machine: &&str| {
            let machine = literal!(Name, machine);
            self.most(&machine, program) > 0 || self.machines.get(&machine).is_some_and(|limits| limits.availability == Availability::Unreachable)
        };
        match program.copies {
            None => Some(spread(program.machines.iter().copied().filter(is_counted).collect())).filter(|on| on.copies() > 0).into_iter().collect(),
            Some(count) => program.machines.iter().copied().combinations_with_replacement(count.into()).map(spread).collect(),
        }
    }

    fn holds(&self, machine: &Name, placed: &BTreeMap<Name, Assignment>) -> bool {
        let target = literal!(Id<Machine>, machine.as_ref()).into();
        let demand = |program: &Program, on: &Assignment| program.demand.map(|amount| u64::from(amount) * on.on(&target).map_or(0, |copies| copies.get() as u64));
        let (starting, standing): (Vec<_>, Vec<_>) = self.programs.iter().partition_map(|(app, program)| match placed.get(app) {
            Some(on) => Either::Left(demand(program, on)),
            None => Either::Right(demand(program, &program.running)),
        });
        let is_open = placed.iter().all(|(app, on)| self.programs.get(app).is_some_and(|program| on.on(&target).map_or(0, NonZero::get) <= self.most(machine, program)));
        self.machines.get(machine).is_some_and(|limits| {
            let left = limits.memory_bytes.map(|bytes| bytes.saturating_sub(limits.reserved_bytes + limits.unreserved_bytes) >> 30);
            let held = [limits.cpus.map(u64::from), left, limits.gpus.map(u64::from)];
            is_open
                && held.into_iter().enumerate().all(|(resource, held)| {
                    let [starting, standing] = [&starting, &standing].map(|demands| demands.iter().filter_map(|demand| demand.get(resource)).sum::<u64>());
                    starting <= held.unwrap_or(0).saturating_sub(standing)
                })
        })
    }

    fn feasible(&self, placing: &BTreeSet<Name>) -> Vec<BTreeMap<Name, Assignment>> {
        let choices = self.programs.iter().filter(|(app, _)| placing.contains(*app));
        let choices = choices.map(|(app, program)| self.choices(program).into_iter().map(|on| (app.clone(), on)).collect_vec());
        let placed = choices.multi_cartesian_product().map(BTreeMap::from_iter);
        placed.filter(|placed| self.machines.keys().all(|machine| self.holds(machine, placed))).collect()
    }

    fn score(&self, placed: &BTreeMap<Name, Assignment>) -> (Reverse<usize>, [usize; 3], Reverse<Decimal>) {
        let limits = |machine: &Id<{ Kind::Machine }>| self.machines.get(machine.name());
        let is_leaving = |target: &ComputeTarget| target.try_as_machine_ref().and_then(limits).is_some_and(|limits| matches!(limits.availability, Availability::Cordoned | Availability::Retiring));
        let leaving = placed.values().flat_map(Assignment::running).filter(|(target, _)| is_leaving(target)).map(|(_, copies)| copies.get()).sum();
        let sites = |on: &Assignment| on.machines().filter_map(|machine| limits(machine)?.failure_domain.as_ref()).collect::<BTreeSet<_>>().len();
        let apart = placed.values().filter(|on| on.copies() > 1).map(sites).sum();
        let spread = placed.values().map(|on| on.machines().count()).sum();
        let staying = |on: &Assignment, program: &Program| program.running.running().map(|(target, held)| on.on(target).map_or(0, |copies| copies.min(held).get())).sum::<usize>();
        let kept = placed.iter().filter_map(|(app, on)| Some(staying(on, self.programs.get(app)?))).sum();
        let used = self.programs.iter().filter(|(app, _)| !placed.contains_key(*app)).flat_map(|(_, program)| program.running.machines()).collect::<BTreeSet<_>>();
        let opened = placed.values().flat_map(Assignment::machines).filter(|machine| !used.contains(machine)).collect::<BTreeSet<_>>();
        (Reverse(leaving), [apart, spread, kept], Reverse(opened.into_iter().filter_map(|machine| Some(limits(machine)?.cost?.hourly)).sum()))
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn machines() -> impl Strategy<Value = Limits> {
    let amounts = uniform3(option::weighted(0.95, 2_u32..=8));
    let sites = option::of(select(vec!["graz", "vienna"]));
    let leaving = select(vec![Availability::Cordoned, Availability::Retiring, Availability::Lost, Availability::Unreachable]);
    let others = uniform2(select(vec![0_u64, 0, 0, 1 << 30]));
    let parts = (prop_oneof![6 => Just(Availability::Active), 1 => leaving], amounts, others, sites, 0_i64..=5);
    parts.prop_map(|(availability, [cpus, gibibytes, gpus], [reserved_bytes, unreserved_bytes], sited, price)| Limits {
        availability,
        cpus,
        memory_bytes: gibibytes.map(|count| u64::from(count) << 30),
        reserved_bytes,
        unreserved_bytes,
        gpus,
        disk_bytes: Some(80 << 30),
        failure_domain: sited.map(site),
        cost: hourly(price),
        ..Limits::default()
    })
}

fn packings(sizes: RangeInclusive<usize>, programs: RangeInclusive<usize>, most: u16) -> impl Strategy<Value = Packing> {
    (sizes, programs).prop_flat_map(move |(count, programs)| {
        let names = ["box", "far", "web", "yard"].into_iter().take(count).collect_vec();
        let running = vec((select(names.clone()), 1_usize..=2), 0..=2).prop_map(|places| on(&places));
        let program = (uniform3(0_u32..=3), option::weighted(0.75, 1..=most), subsequence(names.clone(), 1..=count), running, weighted(0.6));
        let program = program.prop_map(|(demand, copies, machines, running, is_chosen)| Program { demand, copies, machines, running, is_chosen });
        (vec(machines(), count), vec(program, programs)).prop_map(move |(machines, programs)| Packing {
            machines: names.iter().map(|name| literal!(Name, name)).zip(machines).collect(),
            programs: ["api", "blog", "desk", "mail", "shop"].map(|name| literal!(Name, name)).into_iter().zip(programs).collect(),
        })
    })
}

fn drawn() -> impl Strategy<Value = Packing> { prop_oneof![2 => packings(1..=3, 1..=3, 3), 1 => packings(4..=4, 4..=5, 1)] }

fn site(name: &str) -> FailureDomain { FailureDomain::Site(literal!(Name, name)) }

fn of_shop<const COUNT: usize>(production: zirbana_declarations::Environment, processes: [(&str, Process); COUNT]) -> Backend {
    studio(production).apps(processes.into_iter().fold(app("shop", node("shop")), |app, (name, process)| app.processes(name, process)))
}

fn entered(target: impl Into<RouteTarget>) -> zirbana_declarations::Environment {
    let search = container("search", "busybox:1.37.0").port(8_080);
    production(["web"]).zone(cloudflare::zone("example.com")).ingress(ingress(entrance(server("web"), "203.0.113.7"))).containers(search).routes(route(target))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SEARCH]

#[property_test]
fn the_search_places_all_that_fits_in_the_best_way_or_says_that_it_stopped(#[strategy = drawn()] packing: Packing, #[strategy = option::weighted(0.3, 0_u64..=6)] nodes: Option<u64>) {
    let Fleet { document, environment, evidence } = packing.fleet()?;
    let outcome = scheduled(&document, &environment, packing.change(), evidence)?.solve(SearchLimits { nodes, .. });
    let is_untried = |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Untried(_));
    let is_cut = match &outcome {
        Err(PlanError::Interrupted(_)) if nodes.is_some() => return Ok(()),
        Err(PlanError::Conflicts(conflicts)) => conflicts.iter().any(is_untried),
        Err(_) => false,
        Ok(placement) => placement.interruption.is_some() || placement.refused.values().flatten().any(is_untried),
    };
    let placed = packing.placed(outcome)?;
    let answers = packing.feasible(&placed.keys().cloned().collect());
    let left_out = packing.chosen().into_iter().filter(|app| !placed.contains_key(app));
    let left_out = left_out.filter(|app| !packing.feasible(&placed.keys().chain([app]).cloned().collect()).is_empty()).collect_vec();
    let best = answers.iter().map(|answer| packing.score(answer)).max();
    prop_assert!(answers.contains(&placed), "{:?} breaks a limit", placed);
    prop_assert!(nodes.is_some() || !is_cut, "an unlimited search stopped at {:?}", placed);
    prop_assert!(is_cut || left_out.is_empty() && best == Some(packing.score(&placed)), "{:?} leaves out {:?}, or reaches less than {:?}", placed, left_out, best);
}

#[property_test]
fn reviewed_places_stand_where_better_ones_exist(#[strategy = drawn()] packing: Packing) {
    let fleet = packing.fleet()?;
    let placing = packing.placed(fleet.changed(packing.change()))?.into_keys().collect();
    let Some(reviewed) = packing.feasible(&placing).into_iter().min_by_key(|places| packing.score(places)) else { return Ok(()) };
    let fleet = reviewed.iter().fold(fleet, |fleet, (app, on)| fleet.assigned(web(app.as_ref()), on.clone()));
    prop_assert_eq!(packing.placed(fleet.changed(packing.change()))?, reviewed);
}

#[test]
fn reviewed_programs_change_places_together_before_any_other_gets_one() -> Result<(), Failure> {
    let holding = |gibibytes: u64| Limits { availability: Availability::Active, memory_bytes: Some(gibibytes << 30), disk_bytes: Some(80 << 30), cost: hourly(0), ..Limits::default() };
    let using =
        |gibibytes, copies, machines: &[&'static str], running: &[(&str, usize)]| Program { demand: [0, gibibytes, 0], copies, machines: machines.to_vec(), running: on(running), is_chosen: true };
    let programs = [("blog", using(2, Some(1), &["far"], &[])), ("desk", using(1, None, &["box"], &[("far", 1)])), ("mail", using(3, Some(1), &["box", "far"], &[("box", 2)]))];
    let packing = Packing {
        machines: [("box", holding(4)), ("far", holding(3))].map(|(machine, limits)| (literal!(Name, machine), limits)).into(),
        programs: programs.map(|(app, program)| (literal!(Name, app), program)).into(),
    };
    let reviewed = [("desk", "box"), ("mail", "far")].map(|(app, machine)| (literal!(Name, app), on(&[(machine, 1)])));
    let fleet = reviewed.iter().fold(packing.fleet()?, |fleet, (app, on)| fleet.assigned(web(app.as_ref()), on.clone()));
    assert_eq!(packing.placed(fleet.changed(packing.change()))?, BTreeMap::from(reviewed), "each waits for the place the other one leaves");
    Ok(())
}

#[property_test]
fn admission_names_each_machine_that_no_longer_holds_its_copies(#[strategy = drawn()] packing: Packing, #[strategy = vec(machines(), 4)] later: Vec<Limits>) {
    let Ok(placement) = packing.fleet()?.changed(packing.change()) else { return Ok(()) };
    let placed = packing.placed(Ok(placement.clone()))?;
    let later = Packing { machines: packing.machines.into_keys().zip(later).collect(), ..packing };
    let fleet = later.fleet()?;
    let conflicts = fleet.admission(&placement);
    let named = conflicts.iter().filter_map(|conflict| if let PlacementConflict::Machine { name, .. } = conflict { Some(name) } else { None }).collect::<BTreeSet<_>>();
    let refused = fleet.environment.machines.iter().map(|machine| &machine.id).filter(|machine| placement.admit(Some(machine), &fleet.evidence).is_err());
    prop_assert_eq!(&named, &refused.map(Id::name).collect::<BTreeSet<_>>(), "machines admitted one after the other");
    prop_assert_eq!(named, later.machines.keys().filter(|machine| !later.holds(machine, &placed)).collect::<BTreeSet<_>>(), "machines that hold {:?}", placed);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_second_deployment_moves_nothing_and_leaves_each_server_its_memory(#[strategy = backends()] backend: zirbana_placement_tests::Backend, unread: [bool; 4]) {
    let [cpus, memory, gpus, disk] = unread;
    let fleet = Fleet::from(backend).with("box", |limits| {
        *limits = Limits {
            cpus: limits.cpus.filter(|_| !cpus),
            memory_bytes: limits.memory_bytes.filter(|_| !memory),
            gpus: limits.gpus.filter(|_| !gpus),
            disk_bytes: limits.disk_bytes.filter(|_| !disk),
            ..limits.clone()
        };
    });
    let reserved = |placement: &Placement| placement.allocations.iter().map(|held| ((held.workload.clone(), held.machine.clone()), (held.copies, held.compute.memory))).collect::<BTreeMap<_, _>>();
    let first = fleet.placed()?;
    prop_assert_eq!(&first.refused, &BTreeMap::new());
    prop_assert_eq!(reserved(&fleet.deployed(&first).placed()?), reserved(&first));
}

#[test]
fn a_repair_moves_no_copy_from_a_machine_that_does_not_answer() -> Result<(), Failure> {
    let apps = ["away", "near", "split"].map(|name| program(name, Process::new()));
    let fleet = Fleet::new(&studio(production(["box", "web"]).place(place(program("split", Process::new())).replicas(2))).apps(apps))?;
    let fleet = fleet.with("box", |limits| limits.availability = Availability::Unreachable).assigned(web("away"), on(&[("box", 1)]));
    let placement = fleet.assigned(web("near"), on(&[("web", 1)])).assigned(web("split"), on(&[("box", 1), ("web", 1)])).placed()?;
    assert_eq!(["away", "near", "split"].map(|app| copies(&placement, app)), [on(&[]), on(&[("web", 1)]), on(&[])]);
    assert_eq!(placement.refused.keys().map(ToString::to_string).collect_vec(), ["app:away", "app:split"]);
    Ok(())
}

#[rstest]
#[case::refused_for_its_size(
    |fleet: Fleet| fleet.with("box", |limits| limits.cpus = Some(1)),
    |passed: &Passed| matches!(passed, Passed::Refused(PlacementConflict::Machine { conflict: MachineConflict::Capacity { resource: Resource::Cpu, .. }, .. }))
)]
#[case::in_no_other_site(
    |fleet: Fleet| fleet.with("web", |limits| limits.failure_domain = Some(site("graz"))), |passed: &Passed| *passed == Passed::Fewer { goal: Goal::Domains, held: 2, kept: 1 }
)]
#[case::dearer_also_while_a_machine_in_use_has_no_price(
    |fleet: Fleet| fleet.with("box", |limits| limits.cost = hourly(3)).with("far", |limits| limits.cost = None).running(web("blog"), on(&[("far", 1)])),
    |passed: &Passed| matches!(passed, Passed::Costs(more) if more.hourly == Decimal::TWO)
)]
#[case::without_a_known_price(|fleet: Fleet| fleet.with("box", |limits| limits.cost = None), |passed: &Passed| matches!(passed, Passed::Incomparable { cost: None, .. }))]
#[case::priced_in_another_currency(
    |fleet: Fleet| fleet.with("box", |limits| limits.cost = hourly(0).map(|cost| Cost { currency: Currency::USD, ..cost })),
    |passed: &Passed| matches!(passed, Passed::Incomparable { cost: Some(_), .. })
)]
#[case::as_good(|fleet: Fleet| fleet, |passed: &Passed| *passed == Passed::Equal)]
fn a_machine_is_passed_over(#[case] observed: fn(Fleet) -> Fleet, #[case] is_told: fn(&Passed) -> bool) -> Result<(), Failure> {
    let shop = program("shop", Process::new().cpus(2));
    let fleet = Fleet::new(&studio(production(["box", "far", "web"]).place(place(&shop).replicas(2))).apps(shop))?;
    let fleet = fleet.each(|limits| (limits.cost, limits.failure_domain) = (hourly(1), Some(site("vienna")))).with("far", |limits| limits.failure_domain = None);
    let placement = observed(fleet).placed()?;
    let passed = placement.choices.values().flat_map(|choice| choice.passed.values()).collect_vec();
    assert!(matches!(passed.as_slice(), [passed] if is_told(passed)), "{passed:?}");
    Ok(())
}

#[test]
fn a_lost_machine_is_passed_over_as_it_is_unavailable_though_a_copy_ran_there() -> Result<(), Failure> {
    let desk = program("desk", Process::new());
    let fleet = Fleet::new(&studio(production(["box", "web", "yard"]).place(place(&desk).replicas(zirbana_declarations::Replicas::each()))).apps(desk))?;
    let fleet = fleet.with("web", |limits| limits.availability = Availability::Lost).running(web("desk"), on(&[("box", 1), ("web", 1)]));
    let placement = fleet.placed()?;
    let passed = placement.choices.values().flat_map(|choice| choice.passed.values()).collect_vec();
    let unavailable = MachineConflict::Unsuitable { workload: web("desk"), reason: UnsuitableReason::Unavailable }.on(&literal!(Name, "web"));
    assert_eq!((copies(&placement, "desk"), passed), (on(&[("box", 1), ("yard", 1)]), vec![&Passed::Refused(unavailable)]));
    Ok(())
}

// --- [CAPACITY]

#[rstest]
#[case::a_neighbor_whose_limit_was_raised(&[("app:blog/process:web", 1, 256)], &[("app:blog/process:web", 1, 768)], Some(("app:blog/process:web", 768)))]
#[case::a_neighbor_that_started(&[], &[("app:blog/process:web", 1, 768)], Some(("app:blog/process:web", 768)))]
#[case::more_copies_of_a_neighbor(&[], &[("app:blog/process:web", 5, 0)], Some(("app:blog/process:web", 640)))]
#[case::more_runs_of_a_task(&[("app:export/process:web", 1, 0)], &[("app:export/process:web", 5, 0)], Some(("app:export/process:web", 640)))]
#[case::a_server_that_started_again(&[], &[("instance:store", 1, 0)], Some(("instance:store", 1_024)))]
#[case::neighbors_that_exchanged_their_limits(
    &[("app:blog/process:web", 1, 384), ("app:desk/process:web", 1, 128)], &[("app:blog/process:web", 1, 128), ("app:desk/process:web", 1, 384)], None
)]
#[case::the_app_and_a_neighbor_that_exchanged_their_limits(
    &[("app:blog/process:web", 1, 128), ("app:shop/process:web", 1, 768)], &[("app:blog/process:web", 1, 384), ("app:shop/process:web", 1, 512)], None
)]
fn admission_counts_the_present_state_of(#[case] before: &[(&str, usize, u64)], #[case] now: &[(&str, usize, u64)], #[case] held: Option<(&str, u64)>) -> Result<(), Failure> {
    let neighbor = |name: &str| program(name, Process::new().memory("128MiB"));
    let apps = [program("shop", Process::new().memory("512MiB")), neighbor("blog"), neighbor("desk"), program("export", Process::new().memory("128MiB").run(ProcessRun::manual()))];
    let fleet = Fleet::new(&studio(production(["web"])).apps(apps))?.each(|limits| limits.memory_bytes = Some(1 << 30));
    let fleet = fleet.keeping("instance:store".parse()?, (ResourceKind::Kv, ServiceEngine::KeyValue(zirbana_valkey::Engine::Valkey)), "web");
    let observing = |observed: &[(&str, usize, u64)]| {
        observed.iter().try_fold(fleet.clone(), |fleet, &(workload, copies, limit)| {
            let workload = workload.parse::<Address>()?;
            Ok::<_, Failure>(fleet.running(workload.clone(), on(&[("web", copies)])).limited(workload, "web", limit))
        })
    };
    let conflicts = observing(now)?.admission(&observing(before)?.applied("app:shop".parse()?)?);
    let short = conflicts.iter().map(|conflict| if let Some(MachineConflict::Capacity { resource: Resource::Memory, held, .. }) = of_machine(conflict) { held.clone() } else { BTreeMap::new() });
    let held = held.map(|(workload, mebibytes)| Ok::<_, Failure>(BTreeMap::from([(workload.parse::<Address>()?, mebibytes << 20)]))).transpose()?;
    assert_eq!(short.collect_vec(), Vec::from_iter(held), "{conflicts:?}");
    Ok(())
}

#[rstest]
#[case::an_app("app:export/process:web", studio(production(["web"])).apps(program("export", Process::new().run(ProcessRun::manual()).memory("1GiB"))))]
#[case::a_container("container:batch", studio(production(["web"]).containers(container("batch", "busybox:1.37.0").run(ContainerRun::Manual).memory("1GiB"))))]
fn only_the_first_run_of_a_task_takes_the_room_that_its_registration_holds(#[case] task: Address, #[case] declared: Backend) -> Result<(), Failure> {
    let fleet = Fleet::new(&declared)?.each(|limits| limits.memory_bytes = Some(1 << 30));
    let placement = fleet.clone().running(task.clone(), on(&[("web", 1)])).placed()?;
    let twice = fleet.running(task, on(&[("web", 2)]));
    let is_short = |conflicts: Vec<PlacementConflict>| conflicts.iter().any(|conflict| matches!(of_machine(conflict), Some(MachineConflict::Capacity { resource: Resource::Memory, .. })));
    assert_eq!([twice.admission(&placement), refusals(twice.placed())?].map(is_short), [true, true]);
    Ok(())
}

#[test]
fn each_machine_reserves_the_limit_of_its_own_copy_or_the_declared_one_where_that_is_more() -> Result<(), Failure> {
    let shop = program("shop", Process::new().memory("1GiB"));
    let fleet = Fleet::new(&studio(production(["box", "web"]).place(place(&shop).replicas(zirbana_declarations::Replicas::each()))).apps(shop))?;
    let fleet = fleet.running(web("shop"), on(&[("box", 1), ("web", 1)])).limited(web("shop"), "box", 2_048).limited(web("shop"), "web", 512);
    let placement = fleet.with("web", |limits| limits.memory_bytes = Some(1 << 30)).placed()?;
    let reserved = placement.allocations.iter().map(|held| (held.machine.name().to_string(), held.compute.memory.map(|Size(bytes)| bytes.get() >> 20)));
    assert_eq!(reserved.collect_vec(), [("box".to_owned(), Some(2_048)), ("web".to_owned(), Some(1_024))]);
    Ok(())
}

#[rstest]
#[case::cpus_for_all_of_them_at_once(
    of_shop(production(["box", "web"]), ["a", "b", "c"].map(|name| (name, Process::new().cpus(3)))), |_: &mut Limits| (),
    |conflicts: &[PlacementConflict]| {
        matches!(
            conflicts,
            [PlacementConflict::Joint(workloads), PlacementConflict::Machine { conflict: MachineConflict::Capacity { resource: Resource::Cpu, needed, observed: Some(4_000), .. }, .. }, ..]
                if workloads.len().get() == 3 && needed.values().eq(&[3_000_u64; 2])
        )
    }
)]
#[case::disk_for_their_logs(
    of_shop(production(["web"]), [("web", Process::new())]), |limits: &mut Limits| limits.disk_bytes = Some(1 << 20),
    |conflicts: &[PlacementConflict]| matches!(conflicts, [PlacementConflict::Machine { conflict: MachineConflict::Capacity { resource: Resource::Disk, .. }, .. }, ..])
)]
#[case::a_port_for_each(
    of_shop(production(["web"]), ["a", "b"].map(|name| (name, Process::new().port(3_000)))), |_: &mut Limits| (),
    |conflicts: &[PlacementConflict]| matches!(conflicts, [PlacementConflict::Machine { conflict: MachineConflict::Port { claims, .. }, .. }, ..] if claims.len() == 2)
)]
#[case::a_port_that_the_entrance_leaves_free(
    of_shop(entered(container("search", "busybox:1.37.0")), [("web", Process::new().port(80))]), |_: &mut Limits| (),
    |conflicts: &[PlacementConflict]| matches!(conflicts, [PlacementConflict::Machine { conflict: MachineConflict::Port { .. }, .. }, ..])
)]
#[case::a_port_that_ssh_leaves_free(
    of_shop(
        environment("production").machines(machine("web", droplet("s-1vcpu-1gb").region("fra1")).existing("7").connection(MachineConnection::new().port(3_000))),
        [("web", Process::new().port(3_000))]
    ),
    |_: &mut Limits| (), |conflicts: &[PlacementConflict]| matches!(conflicts, [PlacementConflict::Machine { conflict: MachineConflict::Port { .. }, .. }, ..])
)]
#[case::a_port_that_no_other_program_has_there(
    of_shop(production(["web"]), [("a", Process::new().port(3_000)), ("b", Process::new().port(4_000))]),
    |limits: &mut Limits| limits.listeners = [(Ipv4Addr::new(203, 0, 113, 7), 3_000), (Ipv4Addr::LOCALHOST, 4_000)].map(SocketAddr::from).into(),
    |conflicts: &[PlacementConflict]| matches!(conflicts, [PlacementConflict::Machine { conflict: MachineConflict::Taken { port, .. }, .. }, ..] if port.get() == 4_000)
)]
#[case::an_entrance_that_no_other_program_has(
    of_shop(entered(program("shop", Process::new())), [("web", Process::new().port(3_000))]), |limits: &mut Limits| limits.listeners = [(Ipv4Addr::UNSPECIFIED, 80)].map(SocketAddr::from).into(),
    |conflicts: &[PlacementConflict]| matches!(conflicts, [PlacementConflict::Machine { conflict: MachineConflict::Taken { port, .. }, .. }, ..] if port.get() == 80)
)]
fn programs_need(#[case] declared: Backend, #[case] observed: fn(&mut Limits), #[case] is_told: fn(&[PlacementConflict]) -> bool) -> Result<(), Failure> {
    let conflicts = refusals(Fleet::new(&declared)?.each(observed).placed())?;
    assert!(is_told(&conflicts), "{conflicts:?}");
    Ok(())
}

// --- [EVIDENCE]

#[test]
fn copies_of_one_reading_add_up_and_each_machine_keeps_their_largest_limits() {
    let copy = |(machine, mebibytes): (&str, u64)| Workload::copy(literal!(Id<Machine>, machine), Compute { memory: NonZero::new(mebibytes << 20).map(Size), .. });
    let evidence = [("box", 128), ("web", 512), ("web", 256)].map(|seen| (web("shop"), copy(seen))).into_iter().collect::<Evidence>();
    let compute = [("box", 128), ("web", 512)].map(|largest| copy(largest).compute).into_iter().flatten().collect();
    assert_eq!(evidence.workloads, BTreeMap::from([(web("shop"), Workload { running: Some(on(&[("box", 1), ("web", 2)])), compute, .. })]));
}

#[rstest]
#[case::the_copy_that_is_gone_from_a_listed_machine("app:shop/process:web", &["web"], &[], &[])]
#[case::the_copy_that_moved("app:shop/process:web", &["box", "web"], &[("box", 1)], &[("box", 1)])]
#[case::no_copy_on_a_machine_it_did_not_list("app:shop/process:web", &[], &[], &[("web", 1)])]
#[case::the_copies_that_joined_the_one_it_knew("app:shop/process:web", &[], &[("web", 2)], &[("web", 2)])]
#[case::nothing_of_a_server_it_does_not_see("instance:main", &["web"], &[], &[("web", 1)])]
#[case::the_server_it_finds_elsewhere("instance:main", &["web"], &[("box", 1)], &[("box", 1)])]
fn a_later_reading_replaces(#[case] workload: Address, #[case] listed: &[&str], #[case] seen: &[(&str, usize)], #[case] want: &[(&str, usize)]) {
    let reading = |places: &[(&str, usize)]| -> Evidence { (!places.is_empty()).then(|| (workload.clone(), Workload { running: Some(on(places)), .. })).into_iter().collect() };
    let mut later = reading(&[("web", 1)]).refreshed(reading(seen), |machine| listed.contains(&machine.name().as_ref()));
    assert_eq!(later.workloads.remove(&workload).and_then(|known| known.running), Some(on(want)).filter(|on| !on.0.is_empty()));
}
