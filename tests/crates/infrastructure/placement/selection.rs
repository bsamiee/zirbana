use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{NEBTreeSet, nebts};
use proptest::prelude::{Just, ProptestConfig, Strategy, TestCaseError, any, prop_assert_eq};
use proptest::property_test;
use proptest::sample::{select, subsequence};
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, ProcessReference};
use zirbana::resource::Request;
use zirbana::resource::queue::Role as QueueRole;
use zirbana_placement::PlanError;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::placement::Placement;
use zirbana_placement::scheduling::Evidence;
use zirbana_placement::selection::{Change, Role};
use zirbana_placement::services::Instance;
use zirbana_placement_tests::{Backend, backends, changed, deployed, observed, solved};

use crate::Failure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Release {
    backend: Backend,
    earlier: Vec<Address>,
    chosen: Address,
    lists_resources: bool,
}

struct Outcome {
    running: BTreeSet<Address>,
    existing: BTreeSet<Address>,
    changing: BTreeSet<Address>,
    evidence: Evidence,
    after: Placement,
}

impl Release {
    fn applied(&self) -> Result<Outcome, TestCaseError> {
        let Backend { document, environment } = &self.backend;
        let earlier = NEBTreeSet::try_from_set(self.earlier.iter().cloned().collect());
        let before = earlier.map(|chosen| reachable(changed(document, environment, Change { chosen: Some(chosen), .. }, observed(environment)))).transpose()?;
        let running = before.iter().flat_map(|before| &before.processes).map(|run| Address::from(&run.process.app)).collect::<BTreeSet<_>>();
        let mut evidence = before.map_or_else(|| observed(environment), |before| deployed(&before, observed(environment)));
        let existing = evidence.present.iter().chain(evidence.running.keys()).cloned().collect();
        let is_implied = |address: &Address| self.apps(&running).any(|app| Address::from(&app.id).contains(address) || holds(app).any(|held| held == *address));
        evidence.present.retain(|address| self.lists_resources || !is_implied(address));
        let after = reachable(changed(document, environment, Change { chosen: Some(nebts![self.chosen.clone()]), .. }, evidence.clone()))?;
        let mut changing = BTreeSet::from([self.chosen.clone()]);
        let absent = |joined: &BTreeSet<Address>| self.apps(joined).flat_map(calls).find(|called| !running.contains(called) && !joined.contains(called));
        while let Some(called) = absent(&changing) {
            changing.insert(called);
        }
        Ok(Outcome { running, existing, changing, evidence, after })
    }

    fn removed(&self) -> Result<(Placement, Result<Placement, PlanError>), Failure> {
        let Backend { document, environment } = &self.backend;
        let before = solved(document, environment, observed(environment))?;
        let evidence = deployed(&before, observed(environment));
        Ok((before, changed(document, environment, Change { chosen: Some(nebts![self.chosen.clone()]), removed: true }, evidence)))
    }

    fn apps(&self, named: &BTreeSet<Address>) -> impl Iterator<Item = &App> { self.backend.document.apps.iter().filter(|app| named.contains(&Address::from(&app.id))) }
}

impl Outcome {
    fn is_included(&self, address: &Address) -> bool { self.after.selection.role(address) == Some(Role::Included) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn releases() -> impl Strategy<Value = Release> {
    backends().prop_flat_map(|drawn| {
        let apps = drawn.document.apps.iter().map(|app| Address::from(&app.id)).collect::<Vec<_>>();
        let release = (Just(drawn), subsequence(apps.clone(), 0..=apps.len()), select(apps), any::<bool>());
        release.prop_map(|(backend, earlier, chosen, lists_resources)| Release { backend, earlier, chosen, lists_resources })
    })
}

fn departures() -> impl Strategy<Value = Release> {
    releases().prop_map(|mut release| {
        if let Some((last, others)) = release.backend.document.apps.split_last_mut() {
            let receives = last.resources.values().any(|request| matches!(request, Request::Receive(_)));
            others.iter_mut().for_each(|app| app.resources.retain(|_, request| !receives || request.queue_role() != Some(QueueRole::Sender)));
            release.chosen = Address::from(&last.id);
        }
        release
    })
}

fn reachable(placement: Result<Placement, PlanError>) -> Result<Placement, TestCaseError> {
    let is_apart = |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Unreachable { destination, .. } if destination.parse::<Address>().is_ok());
    let follows = |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Count { .. } | PlacementConflict::Joint(_));
    match placement {
        Err(PlanError::Conflicts(conflicts)) if conflicts.iter().any(is_apart) && conflicts.iter().all(|conflict| is_apart(conflict) || follows(conflict)) => {
            Err(TestCaseError::reject("what the changed app needs beside it already runs on different machines"))
        }
        placement => Ok(placement?),
    }
}

fn requests(app: &App) -> impl Iterator<Item = (Address, &Request)> { app.resources.iter().map(move |(key, request)| (request.address(&app.id, key), request)) }

fn calls(app: &App) -> impl Iterator<Item = Address> { requests(app).filter(|(_, request)| matches!(request, Request::Process(_))).filter_map(|(process, _)| process.parent()) }

fn holds(app: &App) -> impl Iterator<Item = Address> {
    requests(app).filter(|(_, request)| !matches!(request, Request::Process(_)) && request.queue_role() != Some(QueueRole::Sender)).map(|(address, _)| address)
}

fn helpers(placement: &Placement) -> Result<Vec<(Address, Address)>, Failure> {
    let instances = &placement.resources.instances;
    let helped = instances.iter().filter_map(|instance| Some((instance, instance.placed.machine()?))).map(|(instance, machine)| {
        let relay = format!("{machine}/daemon:outbox-relay").parse::<Address>()?;
        let relayed = instance.shares.iter().filter(|share| share.kind.messages().next().is_some()).map(|share| (share.owner.clone(), relay.clone()));
        let beside = instances.iter().filter(|other| other.category == ServiceKind::ReverseProxy && other.placed.machine() == Some(machine));
        let proxied = beside.filter(|_| instance.category == ServiceKind::Resource(ResourceKind::Bucket)).map(|proxy| (instance.address(), proxy.address()));
        Ok(relayed.chain(proxied).collect::<Vec<_>>())
    });
    Ok(helped.collect::<Result<Vec<_>, Failure>>()?.concat())
}

fn uses(app: &App, placement: &Placement) -> Result<BTreeSet<Address>, Failure> {
    let bindings = Bindings::new(&placement.resources.instances);
    let reached = requests(app).zip(app.resources.keys()).map(|((address, _), key)| {
        let served = match bindings.get(app, key)?.ok_or(Failure::Missing("binding"))? {
            Binding::Process(_) => Vec::new(),
            Binding::Service(service) => iter::once((service.instance, service.share)).chain(bindings.work_database(&address)).flat_map(|(instance, share)| [instance.address(), share.owner.clone()]).collect(),
        };
        Ok(served.into_iter().chain([address]).collect::<Vec<_>>())
    });
    let reached = reached.collect::<Result<Vec<_>, Failure>>()?.into_iter().flatten().collect::<BTreeSet<_>>();
    let helping = helpers(placement)?.into_iter().filter(|(served, _)| reached.contains(served)).map(|(_, helper)| helper).collect();
    Ok(&reached | &helping)
}

fn hosts(placement: &Placement) -> BTreeMap<Address, BTreeMap<Name, usize>> {
    grouped(placement.allocations().map(|allocation| (allocation.workload.clone(), [(allocation.machine.name().clone(), allocation.copies)])))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_change_deploys_every_process_of_the_chosen_app_and_of_each_absent_app_it_calls(#[strategy = releases()] release: Release) {
    let outcome = release.applied()?;
    let processes = release.apps(&outcome.changing).flat_map(|app| app.processes().map(move |(name, _)| ProcessReference { app: app.id.clone(), process: name.clone() }));
    let processes = processes.map(|process| Address::from(&process)).collect::<BTreeSet<_>>();
    let selected = outcome.after.selection.0.keys().filter(|address| matches!(address.kind(), Kind::App | Kind::Process) && outcome.is_included(address));
    prop_assert_eq!(selected.cloned().collect::<BTreeSet<_>>(), &outcome.changing | &processes, "for {}\n{}", release.chosen, outcome.after.selection);
    let placed = hosts(&outcome.after);
    prop_assert_eq!(processes.iter().filter(|process| !placed.contains_key(*process)).collect::<Vec<_>>(), Vec::<&Address>::new(), "processes without a machine");
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_change_includes_the_resources_that_are_absent_or_that_no_other_app_holds(#[strategy = releases()] release: Release) {
    let outcome = release.applied()?;
    for held in release.apps(&(&outcome.running | &outcome.changing)).flat_map(holds) {
        let holders = release.backend.document.apps.iter().filter(|app| holds(app).any(|other| other == held)).map(|app| Address::from(&app.id)).collect::<BTreeSet<_>>();
        let joins = !outcome.existing.contains(&held) || holders.is_subset(&outcome.changing);
        prop_assert_eq!(outcome.is_included(&held), joins, "{} held by {:?}\n{}", held, holders, outcome.after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn whatever_a_changing_app_uses_exists_or_is_created_with_it(#[strategy = releases()] release: Release) {
    let outcome = release.applied()?;
    prop_assert_eq!(&outcome.after.refused, &BTreeMap::new());
    for app in release.apps(&outcome.changing) {
        let is_ready = |address: &Address| outcome.is_included(address) || outcome.existing.contains(address) && outcome.after.selection.role(address) == Some(Role::Required);
        let missing = uses(app, &outcome.after)?.into_iter().filter(|address| !is_ready(address)).collect::<Vec<_>>();
        prop_assert_eq!(missing, Vec::new(), "used by {}\n{}", app.id, outcome.after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_relay_or_storage_proxy_is_included_exactly_with_a_share_or_instance_it_serves(#[strategy = releases()] release: Release) {
    let outcome = release.applied()?;
    for (helper, served) in grouped::<_, _, BTreeSet<_>>(helpers(&outcome.after)?.into_iter().map(|(served, helper)| (helper, [served]))) {
        prop_assert_eq!(outcome.is_included(&helper), served.iter().any(|address| outcome.is_included(address)), "{} serves {:?}\n{}", helper, served, outcome.after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_running_app_is_affected_exactly_when_it_uses_something_the_change_or_its_server_includes(#[strategy = releases()] release: Release) {
    let outcome = release.applied()?;
    let shared = outcome.after.resources.instances.iter().filter(|instance| instance.shares.iter().any(|share| outcome.is_included(&share.owner)));
    let servers = shared.map(Instance::address).collect::<BTreeSet<_>>();
    for app in release.apps(&(&outcome.running - &outcome.changing)) {
        let is_touched = uses(app, &outcome.after)?.iter().any(|used| outcome.is_included(used) || servers.contains(used));
        prop_assert_eq!(outcome.after.selection.role(&Address::from(&app.id)), is_touched.then_some(Role::Affected), "{}\n{}", app.id, outcome.after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_change_starts_moves_and_stops_nothing_outside_it(#[strategy = releases()] release: Release) {
    let outcome = release.applied()?;
    let [after, before] = [hosts(&outcome.after), outcome.evidence.running.clone()].map(|mut workloads| {
        workloads.retain(|workload, _| !outcome.is_included(workload));
        workloads
    });
    prop_assert_eq!(after, before, "beside {:?}", outcome.changing);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_process_changes_alone_while_its_app_runs_and_brings_an_absent_app_whole(#[strategy = releases()] release: Release) {
    let Backend { document, environment } = &release.backend;
    let web = format!("{}/process:web", release.chosen).parse::<Address>()?;
    let included = |chosen: &Address, evidence| {
        let after = changed(document, environment, Change { chosen: Some(nebts![chosen.clone()]), .. }, evidence)?;
        Ok::<_, PlanError>(after.selection.0.into_iter().filter(|(address, member)| member.role == Role::Included && address.kind() != Kind::Route).map(|(address, _)| address).collect::<BTreeSet<_>>())
    };
    let running = deployed(&solved(document, environment, observed(environment))?, observed(environment));
    prop_assert_eq!(included(&web, running)?, BTreeSet::from([web.clone()]), "while everything runs");
    prop_assert_eq!(included(&web, observed(environment))?, included(&release.chosen, observed(environment))?, "while nothing runs");
}

// --- [REMOVAL]

#[property_test(config = ProptestConfig::with_cases(64))]
fn an_app_can_go_unless_another_calls_it_or_sends_to_its_queue(#[strategy = releases()] release: Release) {
    let Release { backend: Backend { document, .. }, chosen, .. } = &release;
    let (going, staying): (Vec<_>, Vec<_>) = document.apps.iter().partition(|app| Address::from(&app.id) == *chosen);
    let received = going.into_iter().flat_map(requests).filter(|(_, request)| matches!(request, Request::Receive(_))).map(|(queue, _)| queue).collect::<BTreeSet<_>>();
    let users = staying.into_iter().filter(|app| requests(app).any(|(address, _)| chosen.contains(&address) || received.contains(&address)));
    let user = |conflict| if let PlacementConflict::Stranded(link) = conflict { link.from.segments().first().cloned().map(Address::from) } else { None };
    let refused = match release.removed()?.1 {
        Err(PlanError::Conflicts(conflicts)) => conflicts.into_iter().map(user).collect(),
        removed => removed.map(|_| Some(BTreeSet::new()))?,
    };
    prop_assert_eq!(refused, Some(users.map(|app| Address::from(&app.id)).collect::<BTreeSet<_>>()), "apps that still use {}", chosen);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_removal_takes_the_processes_and_caches_of_its_app_and_nothing_else(#[strategy = departures()] release: Release) {
    let (before, after) = release.removed()?;
    let after = after?;
    let is_own = |address: &Address| release.chosen.contains(address);
    let caches = before.resources.instances.iter().filter(|instance| instance.category == ServiceKind::Resource(ResourceKind::Cache) && instance.declared.is_none());
    let caches = caches.filter(|instance| instance.shares.iter().all(|share| is_own(&share.owner))).map(Instance::address).collect::<BTreeSet<_>>();
    let mut kept = hosts(&before);
    kept.retain(|workload, _| !is_own(workload) && !caches.contains(workload));
    prop_assert_eq!(hosts(&after), kept, "workloads after {} is gone", release.chosen);
    let resources = |placement: &Placement| placement.resources.instances.iter().flat_map(|instance| instance.shares.iter().map(|share| (instance.address(), share.owner.clone()))).collect();
    let (mut stored, left): (BTreeSet<_>, BTreeSet<_>) = (resources(&before), resources(&after));
    stored.retain(|(_, resource)| !is_own(resource) || resource.kind() != Kind::Cache);
    prop_assert_eq!(left, stored, "resources after {} is gone", release.chosen);
}
