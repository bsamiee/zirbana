use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, nebts};
use proptest::prelude::{Just, ProptestConfig, Strategy, any, prop_assert, prop_assert_eq};
use proptest::property_test;
use proptest::sample::{select, subsequence};
use zirbana::app::App;
use zirbana::daemon::OUTBOX_RELAY;
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::literal;
use zirbana::project::Document;
use zirbana::reference::{Address, Kind, Segment};
use zirbana::resource::Request;
use zirbana::resource::queue::Role as QueueRole;
use zirbana_placement::PlanError;
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::placement::Placement;
use zirbana_placement::selection::{Change, Role};
use zirbana_placement::services::{DeliveryMode, Instance, InstancePlacement};
use zirbana_placement_tests::{Backend, backends, changed, deployed, observed, solved};

use crate::Failure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Release {
    backend: Backend,
    earlier: Vec<Address>,
    chosen: Address,
}

#[derive(Debug)]
struct Consumer {
    holds: BTreeSet<Address>,
    uses: BTreeSet<Address>,
    calls: BTreeSet<Address>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn releases() -> impl Strategy<Value = Release> {
    backends().prop_flat_map(|backend| {
        let apps = backend.document.apps.iter().map(|app| Address::from(&app.id)).collect::<Vec<_>>();
        (Just(backend), subsequence(apps.clone(), 0..=apps.len()), select(apps)).prop_map(|(backend, earlier, chosen)| Release { backend, earlier, chosen })
    })
}

fn reached(edges: &[(Address, Address)], from: impl IntoIterator<Item = Address>) -> BTreeSet<Address> {
    let mut reached = from.into_iter().collect::<BTreeSet<_>>();
    while let Some((_, next)) = edges.iter().find(|(user, used)| reached.contains(user) && !reached.contains(used)) {
        reached.insert(next.clone());
    }
    reached
}

fn fronts(placement: &Placement) -> Vec<(Address, Address)> {
    let instances = &placement.resources.instances;
    let served = |instance: &&Instance<InstancePlacement>| instance.placed.machine().is_some() && instance.category == ServiceKind::ObjectStorage;
    let pairs = instances.iter().filter(served).cartesian_product(instances.iter().filter(|instance| instance.category == ServiceKind::ReverseProxy));
    let proxied = pairs.filter(|(stored, proxy)| stored.placed.machine() == proxy.placed.machine()).map(|(stored, proxy)| (stored.address(), proxy.address()));
    let relayed = instances.iter().filter(|instance| instance.placed.machine().is_some()).flat_map(|instance| &instance.shares).filter(|share| share.kind.messages().next().is_some());
    proxied.chain(relayed.map(|share| (share.owner.clone(), Segment::Daemon(literal!(Name, OUTBOX_RELAY)).into()))).collect()
}

fn consumers(document: &Document, whole: &Placement, placement: &Placement) -> BTreeMap<Address, Consumer> {
    let shares = whole.resources.instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance.address(), share)));
    let stored = shares.clone().flat_map(|(instance, share)| {
        let messages = share.kind.messages().filter(|message| matches!(message.delivery, DeliveryMode::Stored { .. }));
        messages.map(|message| (message.name.clone(), share.owner.clone())).chain([(share.owner.clone(), instance)])
    });
    let forwarded = shares.flat_map(|(_, share)| {
        let messages = share.kind.messages().filter(|message| matches!(message.delivery, DeliveryMode::Forwarded(_)));
        messages.map(|message| (share.owner.clone(), message.name.clone()))
    });
    let stored = stored.collect::<Vec<_>>();
    let edges = stored.iter().cloned().chain(forwarded).chain(fronts(placement)).collect::<Vec<_>>();
    let consumer = |app: &App| {
        let requests = app.resources.iter().filter(|(_, request)| !matches!(request, Request::Process(_))).map(|(key, request)| (request.address(&app.id, key), request.queue_role()));
        let called = app.resources.values().filter_map(|request| if let Request::Process(called) = request { Some(Address::from(&called.app)) } else { None });
        Consumer {
            holds: reached(&stored, requests.clone().filter(|(_, role)| *role != Some(QueueRole::Sender)).map(|(address, _)| address)),
            uses: reached(&edges, requests.map(|(address, _)| address)),
            calls: called.collect(),
        }
    };
    document.apps.iter().map(|app| (Address::from(&app.id), consumer(app))).collect()
}

fn apps(placement: &Placement) -> BTreeSet<Address> { placement.processes.iter().map(|run| Address::from(&run.process.app)).collect() }

fn hosts(placement: &Placement) -> BTreeMap<Address, BTreeMap<String, usize>> {
    grouped(placement.allocations().map(|allocation| (allocation.workload.clone(), [(allocation.machine.to_string(), allocation.copies)])))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_change_brings_what_it_needs_and_names_every_other_app_it_touches(#[strategy = releases()] release: Release, #[strategy = any::<bool>()] lists_resources: bool) {
    let Release { backend: Backend { document, environment }, earlier, chosen } = &release;
    let whole = solved(document, environment, observed(environment))?;

    let before = NEBTreeSet::try_from_set(earlier.iter().cloned().collect()).map(|earlier| changed(document, environment, Change { chosen: Some(earlier), .. }, observed(environment))).transpose()?;
    let standing = before.as_ref().map_or_default(apps);
    let earlier_consumers = consumers(document, &whole, &whole);
    let held = standing.iter().filter_map(|app| earlier_consumers.get(app)).flat_map(|app| &app.holds).collect::<BTreeSet<_>>();
    let mut evidence = before.as_ref().map_or_else(|| observed(environment), |before| deployed(before, observed(environment)));
    evidence.present.retain(|address| lists_resources || address.kind() == Kind::Instance || !held.contains(address));
    let placement = changed(document, environment, Change { chosen: Some(nebts![chosen.clone()]), .. }, evidence.clone())?;
    let consumers = consumers(document, &whole, &placement);
    let is_absent = |address: &Address| !(evidence.present.contains(address) || evidence.running.contains_key(address) || address.kind() != Kind::Instance && held.contains(address));

    let mut changing = BTreeSet::from([chosen]);
    while let Some(called) = changing.iter().filter_map(|app| consumers.get(*app)).flat_map(|app| &app.calls).find(|called| !changing.contains(called) && !standing.contains(*called)) {
        changing.insert(called);
    }
    let needed = changing.iter().filter_map(|app| consumers.get(*app)).flat_map(|app| &app.uses).collect::<BTreeSet<_>>();
    let is_own = |address: &Address| {
        let mut holders = consumers.iter().filter(|(_, consumer)| consumer.holds.contains(address)).map(|(app, _)| changing.contains(app)).peekable();
        holders.peek().is_some() && holders.all(|is_changing| is_changing)
    };
    let resources = needed.iter().copied().filter(|address| is_absent(address) || is_own(address));
    let processes = whole.processes.iter().filter(|run| changing.contains(&Address::from(&run.process.app))).map(|run| Address::from(&run.process));
    let included = resources.chain(changing.iter().copied()).cloned().chain(processes).collect::<BTreeSet<_>>();
    let configured = fronts(&placement).into_iter().filter(|(served, _)| included.contains(served)).map(|(_, front)| front).collect::<Vec<_>>();
    let included = included.into_iter().chain(configured).collect::<BTreeSet<_>>();
    let got = placement.selection.0.iter().filter(|(address, member)| member.role == Role::Included && address.kind() != Kind::Route);
    prop_assert_eq!(&got.map(|(address, _)| address.clone()).collect::<BTreeSet<_>>(), &included, "included in a change of {} beside {:?}", chosen, standing);
    prop_assert!(needed.iter().all(|address| matches!(placement.selection.role(address), Some(Role::Included | Role::Required))), "needed by {}: {}", chosen, placement.selection);

    let servers = whole.resources.instances.iter().filter(|instance| instance.shares.iter().any(|share| included.contains(&share.owner))).map(Instance::address);
    let touched = included.iter().cloned().chain(servers).collect::<BTreeSet<_>>();
    let is_touched = |consumer: &Consumer| !consumer.uses.is_disjoint(&touched) || !consumer.calls.is_disjoint(&touched);
    let affected = consumers.iter().filter(|(app, consumer)| standing.contains(*app) && !changing.contains(app) && is_touched(consumer)).map(|(app, _)| app).collect::<Vec<_>>();
    prop_assert_eq!(placement.selection.affected().map(|(address, _)| address).filter(|address| address.kind() == Kind::App).collect::<Vec<_>>(), affected, "affected by {}", chosen);

    let after = hosts(&placement);
    let moved = before.iter().flat_map(hosts).filter(|(workload, on)| !included.contains(workload) && after.get(workload) != Some(on)).collect::<Vec<_>>();
    prop_assert!(moved.is_empty(), "{:?} moved with {}", moved, chosen);
    prop_assert_eq!((&placement.refused, changing.iter().all(|app| apps(&placement).contains(*app))), (&BTreeMap::new(), true), "{} is placed", chosen);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_removed_app_leaves_its_data_and_everyone_else_in_place(#[strategy = releases()] release: Release) {
    let Release { backend: Backend { document, environment }, chosen, .. } = &release;
    let before = solved(document, environment, observed(environment))?;
    let consumers = consumers(document, &before, &before);
    let removed = consumers.get(chosen).ok_or(Failure::Missing("removed app"))?;
    let received = document.apps.iter().filter(|app| Address::from(&app.id) == *chosen).flat_map(|app| app.resources.values()).filter(|request| matches!(request, Request::Receive(_)));
    let queue = received.map(|_| "queue:mail".parse::<Address>()).next().transpose()?;
    let stranded = consumers.iter().filter(|(app, consumer)| *app != chosen && (consumer.calls.contains(chosen) || queue.as_ref().is_some_and(|queue| consumer.uses.contains(queue))));
    let stranded = stranded.map(|(app, _)| app.clone()).collect::<BTreeSet<_>>();

    match changed(document, environment, Change { chosen: Some(nebts![chosen.clone()]), removed: true }, deployed(&before, observed(environment))) {
        Err(PlanError::Conflicts(conflicts)) => {
            let refused = conflicts.iter().filter_map(|conflict| if let PlacementConflict::Stranded(link) = conflict { link.from.segments().first().cloned().map(Address::from) } else { None });
            prop_assert_eq!((refused.collect::<BTreeSet<_>>(), stranded.is_empty()), (stranded, false), "removing {}", chosen);
        }
        placement => {
            let placement = placement?;
            prop_assert_eq!(stranded, BTreeSet::new(), "removing {} strands nobody", chosen);
            let stored = |at: &Placement| {
                let instances = at.resources.instances.iter().filter(|instance| instance.category != ServiceKind::Cache);
                instances.flat_map(|instance| instance.shares.iter().map(|share| (instance.address(), share.owner.clone()))).collect::<BTreeSet<_>>()
            };
            prop_assert_eq!(stored(&placement), stored(&before), "data after removing {}", chosen);
            let own = |address: &Address| chosen.contains(address) || address.kind() == Kind::Instance && removed.holds.contains(address);
            let kept = hosts(&before).into_iter().filter(|(workload, _)| !own(workload)).collect::<BTreeMap<_, _>>();
            let after = hosts(&placement);
            prop_assert_eq!(after.iter().filter(|(workload, _)| !own(workload)).map(|(workload, on)| (workload.clone(), on.clone())).collect::<BTreeMap<_, _>>(), kept, "beside {}", chosen);
            prop_assert!(!after.keys().any(|workload| chosen.contains(workload)), "{} still runs", chosen);
        }
    }
}
