use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{NEBTreeSet, nebts};
use proptest::prelude::{Just, ProptestConfig, Strategy, TestCaseError, any, prop_assert_eq};
use proptest::property_test;
use proptest::sample::{select, subsequence};
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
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
    let is_apart = |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Unreachable { .. } | PlacementConflict::Count { .. });
    match placement {
        Err(PlanError::Conflicts(conflicts)) if conflicts.iter().all(is_apart) => Err(TestCaseError::reject("what the change needs on one machine already runs on several")),
        placement => Ok(placement?),
    }
}

fn requests(app: &App) -> impl Iterator<Item = (Address, &Request)> { app.resources.iter().map(move |(key, request)| (request.address(&app.id, key), request)) }

fn calls(app: &App) -> impl Iterator<Item = Address> { requests(app).filter(|(_, request)| matches!(request, Request::Process(_))).filter_map(|(process, _)| process.parent()) }

fn holds(app: &App) -> impl Iterator<Item = Address> {
    requests(app).filter(|(_, request)| !matches!(request, Request::Process(_)) && request.queue_role() != Some(QueueRole::Sender)).map(|(address, _)| address)
}

fn services(app: &App, placement: &Placement) -> Result<Vec<(Vec<Address>, Option<Address>)>, Failure> {
    let instances = &placement.resources.instances;
    let (bindings, relay) = (Bindings::new(instances), "daemon:outbox-relay".parse::<Address>()?);
    let proxy = |machine| {
        let beside = instances.iter().find(|instance| instance.category == ServiceKind::ReverseProxy && instance.placed.machine() == Some(machine));
        beside.map(Instance::address).ok_or(Failure::Missing("storage proxy"))
    };
    let services = app.resources.iter().map(|(key, request)| {
        let address = request.address(&app.id, key);
        let Binding::Service(service) = bindings.get(app, key)?.ok_or(Failure::Missing("binding"))? else { return Ok((vec![address], None)) };
        let home = bindings.work_database(&address);
        let helper = match service.instance.category {
            ServiceKind::ObjectStorage => service.instance.placed.machine().map(proxy).transpose()?,
            _ => home.map(|_| relay.clone()),
        };
        let stores = iter::once((service.instance, service.share)).chain(home).flat_map(|(instance, share)| [instance.address(), share.owner.clone()]);
        Ok((stores.chain([address]).collect(), helper))
    });
    services.collect()
}

fn uses(app: &App, placement: &Placement) -> Result<BTreeSet<Address>, Failure> {
    let services = services(app, placement)?.into_iter();
    Ok(services.flat_map(|(served, helper)| served.into_iter().chain(helper)).collect())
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
    let deployed = release.apps(&(&outcome.running | &outcome.changing)).map(|app| services(app, &outcome.after)).collect::<Result<Vec<_>, _>>()?;
    let served = deployed.into_iter().flatten().filter_map(|(used, helper)| Some((helper?, used)));
    for (helper, used) in grouped::<_, _, BTreeSet<_>>(served) {
        prop_assert_eq!(outcome.is_included(&helper), used.iter().any(|address| outcome.is_included(address)), "{} serves {:?}\n{}", helper, used, outcome.after.selection);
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
    let caches = before.resources.instances.iter().filter(|instance| instance.category == ServiceKind::Cache && instance.declared.is_none());
    let caches = caches.filter(|instance| instance.shares.iter().all(|share| is_own(&share.owner))).map(Instance::address).collect::<BTreeSet<_>>();
    let mut kept = hosts(&before);
    kept.retain(|workload, _| !is_own(workload) && !caches.contains(workload));
    prop_assert_eq!(hosts(&after), kept, "workloads after {} is gone", release.chosen);
    let resources = |placement: &Placement| placement.resources.instances.iter().flat_map(|instance| instance.shares.iter().map(|share| (instance.address(), share.owner.clone()))).collect();
    let (mut stored, left): (BTreeSet<_>, BTreeSet<_>) = (resources(&before), resources(&after));
    stored.retain(|(_, resource)| !is_own(resource) || resource.kind() != Kind::Cache);
    prop_assert_eq!(left, stored, "resources after {} is gone", release.chosen);
}
