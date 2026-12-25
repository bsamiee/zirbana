use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{NEBTreeSet, nebts};
use proptest::prelude::{Just, ProptestConfig, Strategy, TestCaseError, any, prop_assert, prop_assert_eq};
use proptest::property_test;
use proptest::sample::{select, subsequence};
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::reference::Address;
use zirbana::resource::Request;
use zirbana::resource::queue::Role as QueueRole;
use zirbana_placement::PlanError;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::placement::Placement;
use zirbana_placement::scheduling::Evidence;
use zirbana_placement::selection::{Change, Role};
use zirbana_placement::services::{Instance, ServicePlacement};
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
        let is_implied = |address: &Address| self.apps(&running).any(|app| Address::from(&app.id).contains(address) || holds(app).any(|held| held == *address));
        evidence.present.retain(|address| self.lists_resources || !is_implied(address));
        let after = reachable(changed(document, environment, Change { chosen: Some(nebts![self.chosen.clone()]), .. }, evidence.clone()))?;
        let mut changing = BTreeSet::from([self.chosen.clone()]);
        loop {
            let absent = self.apps(&changing).flat_map(calls).filter(|called| !running.contains(called) && !changing.contains(called)).collect::<Vec<_>>();
            if absent.is_empty() {
                break;
            }
            changing.extend(absent);
        }
        Ok(Outcome { running, changing, evidence, after })
    }

    fn removed(&self) -> Result<(Placement, Result<Placement, PlanError>), Failure> {
        let Backend { document, environment } = &self.backend;
        let before = solved(document, environment, observed(environment))?;
        let evidence = deployed(&before, observed(environment));
        Ok((before, changed(document, environment, Change { chosen: Some(nebts![self.chosen.clone()]), removed: true }, evidence)))
    }

    fn apps<'release>(&'release self, named: &'release BTreeSet<Address>) -> impl Iterator<Item = &'release App> { self.backend.document.apps.iter().filter(|app| named.contains(&Address::from(&app.id))) }
}

impl Outcome {
    fn is_included(&self, address: &Address) -> bool { self.after.selection.role(address) == Some(Role::Included) }

    fn neighbors<'outcome>(&'outcome self, release: &'outcome Release) -> impl Iterator<Item = &'outcome App> { release.apps(&self.running).filter(|app| !self.changing.contains(&Address::from(&app.id))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn releases() -> impl Strategy<Value = Release> {
    backends().prop_flat_map(|drawn| {
        let apps = drawn.document.apps.iter().map(|app| Address::from(&app.id)).collect::<Vec<_>>();
        let release = (Just(drawn), subsequence(apps.clone(), 0..=apps.len()), select(apps), any::<bool>());
        release.prop_map(|(backend, earlier, chosen, lists_resources)| Release { backend, earlier, chosen, lists_resources })
    })
}

fn reachable(placement: Result<Placement, PlanError>) -> Result<Placement, TestCaseError> {
    let is_apart = |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Unreachable { .. } | PlacementConflict::Count { .. });
    match placement {
        Err(PlanError::Conflicts(conflicts)) if conflicts.iter().all(is_apart) => Err(TestCaseError::reject("what the change needs on one machine already runs on several")),
        placement => Ok(placement?),
    }
}

fn calls(app: &App) -> impl Iterator<Item = Address> { app.resources.values().filter_map(|request| if let Request::Process(called) = request { Some(Address::from(&called.app)) } else { None }) }

fn holds(app: &App) -> impl Iterator<Item = Address> {
    let held = app.resources.iter().filter(|(_, request)| !matches!(request, Request::Process(_)) && request.queue_role() != Some(QueueRole::Sender));
    held.map(|(key, request)| request.address(&app.id, key))
}

fn reads(app: &App, placement: &Placement) -> Result<BTreeSet<Address>, Failure> {
    let bindings = Bindings::new(&placement.resources.instances);
    let reached = app.resources.iter().map(|(key, request)| match bindings.get(app, key)?.ok_or(Failure::Missing("binding"))? {
        Binding::Process(called) => Ok(vec![called.into()]),
        Binding::Service(service) => {
            let address = request.address(&app.id, key);
            let (home, stored) = bindings.work_database(&address).unwrap_or((service.instance, service.share));
            Ok(vec![address, service.share.owner.clone(), service.instance.address(), stored.owner.clone(), home.address()])
        }
    });
    Ok(reached.collect::<Result<Vec<_>, Failure>>()?.into_iter().flatten().collect())
}

fn helpers(app: &App, placement: &Placement) -> Result<BTreeSet<ServiceKind>, Failure> {
    let bindings = Bindings::new(&placement.resources.instances);
    let served = app.resources.keys().map(|key| bindings.get(app, key)).collect::<Result<Vec<_>, _>>()?.into_iter().flatten();
    let served = served.filter_map(|binding| if let Binding::Service(service) = binding { Some(service) } else { None }).filter(|service| service.instance.placed.engine().is_some());
    let served = served.filter(|service| service.instance.category == ServiceKind::Resource(ResourceKind::Bucket) || service.share.kind.messages().next().is_some());
    Ok(served.map(|service| service.instance.category).collect())
}

fn hosts(placement: &Placement) -> BTreeMap<Address, BTreeMap<String, usize>> {
    grouped(placement.allocations().map(|allocation| (allocation.workload.clone(), [(allocation.machine.to_string(), allocation.copies)])))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_change_deploys_the_chosen_app_and_whole_the_absent_apps_it_calls(#[strategy = releases()] release: Release) {
    let outcome = release.applied()?;
    let runs = outcome.after.processes.iter().map(|run| Address::from(&run.process)).chain(release.backend.document.apps.iter().map(|app| Address::from(&app.id)));
    let (included, others): (Vec<_>, Vec<_>) = runs.partition(|address| outcome.changing.iter().any(|app| app.contains(address)));
    prop_assert!(outcome.changing.iter().all(|app| included.iter().any(|run| run != app && app.contains(run))), "{:?} run", outcome.changing);
    prop_assert!(included.iter().all(|address| outcome.is_included(address)), "{:?} in\n{}", included, outcome.after.selection);
    prop_assert!(!others.iter().any(|address| outcome.is_included(address)), "{:?} outside\n{}", others, outcome.after.selection);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_resource_joins_a_change_when_nobody_else_holds_it_or_it_does_not_exist(#[strategy = releases()] release: Release) {
    let outcome = release.applied()?;
    let apps = &release.backend.document.apps;
    for held in release.apps(&outcome.changing).flat_map(holds) {
        let holders = apps.iter().filter(|app| holds(app).any(|other| other == held)).map(|app| Address::from(&app.id)).collect::<BTreeSet<_>>();
        let exists = outcome.evidence.present.contains(&held) || !holders.is_disjoint(&outcome.running);
        prop_assert_eq!(outcome.is_included(&held), !exists || holders.is_subset(&outcome.changing), "{} held by {:?}\n{}", held, holders, outcome.after.selection);
    }
    let kept = outcome.neighbors(&release).flat_map(holds).filter(|held| outcome.is_included(held)).collect::<Vec<_>>();
    prop_assert_eq!(kept, Vec::new(), "held by running apps outside the change of {:?}", outcome.changing);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn everything_a_changing_app_reads_is_there_after_the_change(#[strategy = releases()] release: Release) {
    let outcome = release.applied()?;
    prop_assert_eq!(&outcome.after.refused, &BTreeMap::new());
    for app in release.apps(&outcome.changing) {
        let missing = reads(app, &outcome.after)?.into_iter().filter(|address| !matches!(outcome.after.selection.role(address), Some(Role::Included | Role::Required))).collect::<Vec<_>>();
        prop_assert_eq!(missing, Vec::new(), "read by {}\n{}", app.id, outcome.after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_running_app_is_named_when_the_change_or_its_servers_hold_something_it_reads(#[strategy = releases()] release: Release) {
    let outcome = release.applied()?;
    let servers = outcome.after.resources.instances.iter().filter(|instance| instance.shares.iter().any(|share| outcome.is_included(&share.owner))).map(Instance::address).collect::<BTreeSet<_>>();
    let helping = release.apps(&outcome.changing).map(|app| helpers(app, &outcome.after)).collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect::<BTreeSet<_>>();
    for app in outcome.neighbors(&release) {
        let (address, reads) = (Address::from(&app.id), reads(app, &outcome.after)?);
        let is_touched = reads.iter().any(|read| outcome.is_included(read) || servers.contains(read));
        let role = outcome.after.selection.role(&address);
        prop_assert!(!is_touched || role == Some(Role::Affected), "{} reads what changes\n{}", address, outcome.after.selection);
        let shares_a_helper = !helpers(app, &outcome.after)?.is_disjoint(&helping);
        prop_assert!(is_touched || shares_a_helper || role.is_none(), "{} shares nothing with {:?}\n{}", address, outcome.changing, outcome.after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn nothing_outside_a_change_moves(#[strategy = releases()] release: Release) {
    let outcome = release.applied()?;
    let after = hosts(&outcome.after);
    let standing = outcome.evidence.running.iter().filter(|(workload, _)| !outcome.is_included(workload));
    let moved = standing.filter(|(workload, on)| after.get(*workload) != Some(&on.iter().map(|(machine, copies)| (format!("machine:{machine}"), *copies)).collect())).collect::<Vec<_>>();
    prop_assert_eq!(moved, Vec::new(), "beside {:?}", outcome.changing);
}

// --- [REMOVAL]

#[property_test(config = ProptestConfig::with_cases(64))]
fn an_app_can_go_unless_another_calls_it_or_sends_to_its_queue(#[strategy = releases()] release: Release) {
    let Release { backend: Backend { document, .. }, chosen, .. } = &release;
    let sends = |app: &App| app.resources.iter().filter(|(_, request)| request.queue_role() == Some(QueueRole::Sender)).map(|(key, request)| request.address(&app.id, key)).collect::<Vec<_>>();
    let held = document.apps.iter().filter(|app| Address::from(&app.id) == *chosen).flat_map(holds).collect::<BTreeSet<_>>();
    let users = document.apps.iter().filter(|app| calls(app).any(|called| called == *chosen) || sends(app).iter().any(|queue| held.contains(queue)));
    let users = users.map(|app| Address::from(&app.id)).filter(|app| app != chosen).collect::<BTreeSet<_>>();
    let refused = match release.removed()?.1 {
        Err(PlanError::Conflicts(conflicts)) => conflicts.into_iter().map(|conflict| if let PlacementConflict::Stranded(link) = conflict { link.from.segments().first().cloned().map(Address::from) } else { None }).collect(),
        removed => removed.map(|_| Some(BTreeSet::new()))?,
    };
    prop_assert_eq!(refused, Some(users), "apps that still use {}", chosen);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_removal_takes_the_processes_and_caches_of_its_app_and_nothing_else(#[strategy = releases()] release: Release) {
    let (before, Ok(after)) = release.removed()? else { return Ok(()) };
    let is_own = |address: &Address| release.chosen.contains(address);
    let caches = before.resources.instances.iter().filter(|instance| instance.category == ServiceKind::Resource(ResourceKind::Cache) && instance.declared.is_none() && instance.shares.iter().all(|share| is_own(&share.owner)));
    let caches = caches.map(Instance::address).collect::<BTreeSet<_>>();
    let mut kept = hosts(&before);
    kept.retain(|workload, _| !is_own(workload) && !caches.contains(workload));
    prop_assert_eq!(hosts(&after), kept, "workloads after {} is gone", release.chosen);
    let stored = |placement: &Placement| {
        let instances = placement.resources.instances.iter().filter(|instance| instance.category != ServiceKind::Resource(ResourceKind::Cache));
        instances.flat_map(|instance| instance.shares.iter().map(|share| (instance.address(), share.owner.clone()))).collect::<BTreeSet<_>>()
    };
    prop_assert_eq!(stored(&after), stored(&before), "data after {} is gone", release.chosen);
}
