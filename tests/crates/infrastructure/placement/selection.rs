use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::nebts;
use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy, TestCaseError, any, prop_assert_eq};
use proptest::{property_test, sample::select};
use rstest::rstest;
use zirbana::filesystem::{SharedFilesystem, Source};
use zirbana::hosting::{ComputeTargets, ResourceKind, ServiceKind, Workload};
use zirbana::literal;
use zirbana::machine::{MachineReference, assets::Disk};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::resource::{Request, queue};
use zirbana::values::View;
use zirbana::{app::App, daemon::HostDuty, errors::grouped};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::dependencies::Relation;
use zirbana_placement::inventory::{Availability, Evidence};
use zirbana_placement::placement::{Intent, Placement, placed};
use zirbana_placement::selection::{Change, Role, Target};
use zirbana_placement::services::{Instance, NativeNames};
use zirbana_placement::{PlacementConflict, PlanError};
use zirbana_placement_tests::{Backend, backends, changed, deployed, observed, solved};
use zirbana_project_tests::decode;
use zirbana_service_manager::supervision::Manager;

use crate::{DB, Failure, app, backend, target, web_app};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Release {
    backend: Backend,
    earlier: Vec<(Address, usize)>,
    chosen: Address,
    lists_resources: bool,
}

struct Deployment {
    running: BTreeSet<Address>,
    existing: BTreeSet<Address>,
    changing: BTreeSet<Address>,
    evidence: Evidence,
}

impl Release {
    fn deployed(&self) -> Result<Deployment, Failure> {
        let Backend { document, environment } = &self.backend;
        let (mut evidence, mut running) = (observed(environment), BTreeSet::new());
        let servers = placed(document, environment, &NativeNames::default()).map_err(PlanError::Refused)?.resources.instances;
        let free = document.apps.iter().flat_map(processes).chain(servers.iter().map(Instance::address)).filter(|workload| self.pinned_machine(workload).is_none()).collect::<BTreeSet<_>>();
        for (app, machine) in &self.earlier {
            let mut steered = evidence.clone();
            let others = steered.machines.values_mut().enumerate().filter(|(index, _)| index != machine);
            others.for_each(|(_, limits)| limits.incompatible.clone_from(&free));
            match changed(document, environment, Change { chosen: Some(nebts![app.clone()]), .. }, steered) {
                Err(PlanError::Conflicts(_)) => (),
                placement => {
                    let placement = placement?;
                    running = placement.processes.iter().map(|run| Address::from(&run.process.app)).collect();
                    evidence = deployed(&placement, observed(environment));
                }
            }
        }
        let existing = evidence.present.iter().chain(evidence.running.keys()).cloned().collect();
        let is_implied = |address: &Address| self.apps(&running).any(|app| Address::from(&app.id).contains(address) || holds(app).any(|held| held == *address));
        evidence.present.retain(|address| self.lists_resources || !is_implied(address));
        let mut changing = BTreeSet::from([self.chosen.clone()]);
        let absent = |joined: &BTreeSet<Address>| self.apps(joined).flat_map(calls).find(|called| !running.contains(called) && !joined.contains(called));
        while let Some(called) = absent(&changing) {
            changing.insert(called);
        }
        Ok(Deployment { running, existing, changing, evidence })
    }

    fn applied(&self) -> Result<(Deployment, Placement), TestCaseError> {
        let deployment = self.deployed()?;
        let change = Change { chosen: Some(nebts![self.chosen.clone()]), .. };
        let after = changed(&self.backend.document, &self.backend.environment, change, deployment.evidence.clone())?;
        Ok((deployment, after))
    }

    fn pinned_machine(&self, workload: &Address) -> Option<&Name> {
        let workload = Workload::Declared(workload.clone());
        let ComputeTargets::Machines(machines) = self.backend.environment.place.iter().find(|row| row.workload == workload)?.on.as_ref()? else { return None };
        if let MachineReference::Machine(machine) = machines.first() { Some(machine.name()) } else { None }
    }

    fn removed(&self) -> Result<(Placement, Result<Placement, PlanError>), Failure> {
        let Backend { document, environment } = &self.backend;
        let before = solved(document, environment, observed(environment))?;
        let evidence = deployed(&before, observed(environment));
        Ok((before, changed(document, environment, Change { chosen: Some(nebts![self.chosen.clone()]), removed: true }, evidence)))
    }

    fn apps(&self, named: &BTreeSet<Address>) -> impl Iterator<Item = &App> { self.backend.document.apps.iter().filter(|app| named.contains(&Address::from(&app.id))) }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn releases() -> impl Strategy<Value = Release> {
    backends().prop_flat_map(|drawn| {
        let apps = drawn.document.apps.iter().map(|app| Address::from(&app.id)).collect::<Vec<_>>();
        let earlier = vec((select(apps.clone()), 0..drawn.environment.machines.len()), 0..=apps.len());
        (Just(drawn), earlier, select(apps), any::<bool>()).prop_map(|(backend, earlier, chosen, lists_resources)| Release { backend, earlier, chosen, lists_resources })
    })
}

fn departures() -> impl Strategy<Value = Release> {
    releases().prop_map(|mut release| {
        if let Some((last, others)) = release.backend.document.apps.split_last_mut() {
            let receives = last.resources.values().any(|request| matches!(request, Request::Receive(_)));
            others.iter_mut().for_each(|app| app.resources.retain(|_, request| !receives || request.queue_role() != Some(queue::Role::Sender)));
            release.chosen = Address::from(&last.id);
        }
        release
    })
}

fn processes(app: &App) -> impl Iterator<Item = Address> {
    let owner = Address::from(&app.id);
    app.processes().map(move |(name, _)| owner.child(Segment::Process(name.clone())))
}

fn requests(app: &App) -> impl Iterator<Item = (Address, &Request)> { app.resources.iter().map(move |(key, request)| (request.address(&app.id, key), request)) }

fn calls(app: &App) -> impl Iterator<Item = Address> { app.resources.values().filter_map(Request::try_as_process_ref).map(|process| Address::from(&process.app)) }

fn holds(app: &App) -> impl Iterator<Item = Address> {
    requests(app).filter(|(_, request)| !matches!(request, Request::Process(_)) && request.queue_role() != Some(queue::Role::Sender)).map(|(address, _)| address)
}

fn service_dependencies(placement: &Placement) -> impl Iterator<Item = (Address, Address)> {
    let instances = &placement.resources.instances;
    let proxies = instances.iter().filter(|instance| instance.category == ServiceKind::ReverseProxy).map(Instance::address);
    let is_distributed = placement.processes.iter().any(|run| run.on.hosts().nth(1).is_some());
    let called = placement.called.keys().filter(move |_| is_distributed).flat_map(move |process| proxies.clone().map(move |proxy| (process.clone(), proxy)));
    let beside = instances.iter().flat_map(|instance| instance.hosting.machines().map(move |machine| (instance, machine))).flat_map(move |(instance, machine)| {
        let relay = Address::from(machine).child(HostDuty::OutboxRelay.into());
        let relayed = instance.shares.iter().filter(|share| share.kind.messages().next().is_some()).map(move |share| (share.owner.clone(), relay.clone()));
        let beside = instances.iter().filter(move |other| other.category == ServiceKind::ReverseProxy && other.hosting.runs_on(machine.name()));
        let proxied = beside.filter(move |_| instance.category == ServiceKind::Resource(ResourceKind::Bucket)).map(move |proxy| (instance.address(), proxy.address()));
        relayed.chain(proxied)
    });
    beside.chain(called)
}

fn reached(view: View<'_>, app: &App, placement: &Placement) -> Result<BTreeSet<Address>, Failure> {
    let bindings = Bindings::new(&placement.resources.instances);
    let reached = bindings.resolve(view, app).map(|(key, connection, binding)| {
        let address = connection.request.address(&app.id, key);
        let services = match binding? {
            Binding::Process(_) | Binding::Endpoint(_) | Binding::Granted(_) => [None, None],
            Binding::Service(service) => [Some((service.instance, service.share)), bindings.home(&address)],
        };
        Ok(iter::once(address).chain(services.into_iter().flatten().flat_map(|(instance, share)| [instance.address(), share.owner.clone()])))
    });
    Ok(reached.collect::<Result<Vec<_>, Failure>>()?.into_iter().flatten().collect())
}

fn is_included(placement: &Placement, address: &Address) -> bool { placement.selection.role(address) == Some(Role::Included) }

fn hosts(placement: &Placement) -> BTreeMap<Address, BTreeMap<Name, usize>> {
    grouped(placement.allocations().map(|allocation| (allocation.workload.clone(), [(allocation.machine.name().clone(), allocation.copies)])))
}

fn choosing(document: &Document, chosen: &str, evidence: Evidence) -> Result<Result<Placement, PlanError>, Failure> {
    Ok(changed(document, target(document)?, Change { chosen: Some(nebts![chosen.parse()?]), .. }, evidence))
}

fn unreached(outcome: Result<Placement, PlanError>) -> Result<Option<String>, Failure> {
    match outcome {
        Err(PlanError::Conflicts(conflicts)) => Ok(conflicts.into_iter().find_map(|conflict| if let PlacementConflict::Unreachable { destination, .. } = conflict { Some(destination) } else { None })),
        placement => Ok(placement.map(|_| None)?),
    }
}

fn publish_shop(machine: &str, entrances: &str) -> Result<(Document, Evidence), Failure> {
    let apps = [web_app("shop", "", r#"{"port":3000}"#)];
    let place = format!(r#","place":[{{"workload":"app:shop/process:web","on":"machine:{machine}"}}]"#);
    let entry = format!(r#","ingress":{{"entrances":{entrances}}},"zone":{{"cloudflare.zone":{{"id":"zone:example.com"}}}},"routes":[{{"target":"app:shop/process:web"}}]"#);
    let stated = |routes: &str| decode(&backend("", &["box", "web"], &apps, &format!("{place}{routes}")));
    let closed = stated("")?;
    let machines = observed(target(&closed)?);
    let before = deployed(&choosing(&closed, "app:shop", machines.clone())??, machines);
    Ok((stated(&entry)?, before))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REACHABILITY]

#[rstest]
#[case::of_the_server_that_sends(r#"{"service":"postgres","id":"instance:primary","serves":["app:shop"]}"#, "instance:primary")]
#[case::of_the_app_whose_database_a_supplier_runs(
    r#"{"service":"postgres","id":"instance:primary","serves":["app:shop"],"hosted":{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}}"#,
    "app:shop/process:web"
)]
fn messages_take_a_path_from_the_machine(#[case] server: &str, #[case] relaying: &str, #[values(true, false)] is_joined: bool) -> Result<(), Failure> {
    let subnet = r#"{"cidr":"10.30.1.0/24","machines":["machine:box","machine:far"]}"#;
    let subnets = if is_joined { subnet } else { "" };
    let place = format!(r#"[{{"workload":"app:blog/process:web","on":"machine:box"}},{{"workload":"postgres","on":"machine:box"}},{{"workload":"{relaying}","on":"machine:far"}}]"#);
    let fields = format!(r#","networks":[{{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[{subnets}]}}],"instances":[{server}],"place":{place}"#);
    let apps = [app("blog", r#""mail":{"receive":{"queue":{"name":"mail"}}}"#), app("shop", r#""db":{"postgres":{}},"mail":{"queue":{"name":"mail"}}"#)];
    let document = decode(&backend("", &["box", "far"], &apps, &fields))?;
    let [far, receiver] = ["machine:far", "machine:box"].map(str::parse::<Id<{ Kind::Machine }>>);
    let (far, receiver) = (far?, receiver?);
    match choosing(&document, "app:shop", observed(target(&document)?))? {
        Ok(placement) => {
            assert_eq!((is_joined, placement.relays.get(&"app:shop/database:db".parse()?)), (true, Some(&BTreeSet::from([far.clone()]))), "{relaying}");
            let carried = placement.connections().remove(&[&far, &receiver]).map(|servers| servers.into_iter().map(ToString::to_string).collect::<Vec<_>>());
            assert_eq!(carried, Some(vec!["main-app-blog-mail".to_owned()]), "{relaying}");
        }
        refused => assert_eq!((is_joined, unreached(refused)?.as_deref()), (false, Some("instance:main-app-blog-mail")), "{relaying}"),
    }
    Ok(())
}

#[test]
fn messages_of_an_app_in_a_cluster_ask_its_members_for_no_path() -> Result<(), Failure> {
    let instance = r#"{"service":"postgres","id":"instance:primary","serves":["app:shop"],"hosted":{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}}"#;
    let clusters = r#"{"id":"cluster:main","distribution":{"k3s":{"version":"v1.37.4+k3s1","servers":["machine:far"]}}}"#;
    let place = r#"{"workload":"app:shop/process:web","on":"cluster:main"},{"workload":"postgres","on":"machine:box"}"#;
    let apps = [app("blog", r#""mail":{"receive":{"queue":{"name":"mail"}}}"#), app("shop", r#""db":{"postgres":{}},"mail":{"queue":{"name":"mail"}}"#)];
    let document = decode(&backend("", &["box", "far"], &apps, &format!(r#","clusters":[{clusters}],"instances":[{instance}],"place":[{place}]"#)))?;
    let placement = choosing(&document, "app:shop", observed(target(&document)?))??;
    let relays = [("app:blog/queue:mail".parse()?, BTreeSet::from(["machine:box".parse()?])), ("app:shop/database:db".parse()?, BTreeSet::new())];
    assert_eq!(placement.relays, BTreeMap::from(relays));
    Ok(())
}

#[rstest]
#[case::none(Some(vec![]), None)]
#[case::the_queue(Some(vec!["mail"]), Some("queue:mail"))]
#[case::unread(None, Some("queue:mail"))]
fn unchanged_database_retains_recorded_messages(#[case] held: Option<Vec<&str>>, #[case] forwards: Option<&str>) -> Result<(), Failure> {
    let apps = [app("api", DB), app("blog", r#""mail":{"receive":{"queue":{"name":"mail"}}}"#), app("shop", r#""db":{"postgres":{}},"mail":{"queue":{"name":"mail"}}"#)];
    let document = decode(&backend("", &["box"], &apps, r#","instances":[{"service":"postgres","id":"instance:primary","serves":["app:api","app:shop"]}]"#))?;
    let machines = observed(target(&document)?);
    let owner = "app:shop/database:db".parse::<Address>()?;
    let before = deployed(&choosing(&document, "app:shop", machines.clone())??, machines);
    let messages = held.iter().map(|held| (owner.clone(), held.iter().map(ToString::to_string).collect())).collect();
    let placement = choosing(&document, "app:api", Evidence { messages, ..before })??;
    let shares = placement.resources.instances.iter().flat_map(|instance| &instance.shares).filter(|share| share.owner == owner);
    assert_eq!(shares.flat_map(|share| share.kind.messages()).map(|message| message.name.to_string()).collect::<Vec<_>>(), Vec::from_iter(forwards), "{held:?}");
    Ok(())
}

#[rstest]
#[case::with_its_app("app:shop", r#""machine:web""#)]
#[case::alone("route:example.com", r#""machine:web""#)]
#[case::beside_an_entrance_that_does("route:example.com", r#"["machine:box","machine:web"]"#)]
fn every_entrance_must_reach_the_running_process(#[case] chosen: &str, #[case] entrances: &str) -> Result<(), Failure> {
    let (open, before) = publish_shop("box", entrances)?;
    assert_eq!(unreached(choosing(&open, chosen, before)?)?.as_deref(), Some("machine:web"), "{chosen} with the shop on box and entrances {entrances}");
    Ok(())
}

#[rstest]
#[case::private_address("url", Some("app:api/process:web"))]
#[case::public_address("publicUrl", None)]
fn only_a_private_address_places_a_program_beside_its_producer(#[case] field: &str, #[case] unreachable: Option<&str>) -> Result<(), Failure> {
    let reading = format!(r#"{{"env":{{"API":{{"output":{{"from":"app:api/process:web","field":"{field}"}}}}}}}}"#);
    let apps = [web_app("api", "", r#"{"port":8080}"#), web_app("shop", "", &reading)];
    let place = r#","place":[{"workload":"app:api/process:web","on":"machine:far"},{"workload":"app:shop/process:web","on":"machine:box"}]"#;
    let document = decode(&backend("", &["box", "far"], &apps, place))?;
    assert_eq!(unreached(choosing(&document, "app:shop", observed(target(&document)?))?)?.as_deref(), unreachable, "the shop reads `{field}` of an app on another machine");
    Ok(())
}

#[test]
fn admission_keeps_a_process_with_its_shared_volume() -> Result<(), Failure> {
    let apps = ["shop", "blog"].map(|name| web_app(name, "", r#"{"mounts":{"/uploads":"volume:files"}}"#));
    let document = decode(&backend("", &["web", "box"], &apps, r#","volumes":[{"id":"volume:files"}]"#))?;
    let environment = target(&document)?;
    let volume = "volume:files".parse::<Address>()?;
    let mut before = observed(environment);
    before.running.insert(volume.clone(), BTreeMap::from([("web".parse()?, 1)]));
    let placement = choosing(&document, "app:shop", before.clone())??;
    let other = literal!(Name, "box");
    let refusal = |evidence: &Evidence| match placement.admit(evidence).result {
        Err(PlanError::Conflicts(conflicts)) => conflicts.into_iter().next(),
        _ => None,
    };
    before.running.entry(volume.clone()).or_default().insert(other.clone(), 1);
    assert_matches!(refusal(&before), Some(PlacementConflict::Unsuitable { workload, machine, .. }) if workload == volume && machine == other);
    before.retained.insert(volume.clone(), BTreeSet::from([other]));
    let process = "app:shop/process:web".parse::<Address>()?;
    assert_eq!(refusal(&before), Some(PlacementConflict::Unreachable { workload: process, machine: literal!(Name, "web"), destination: volume.to_string() }));
    Ok(())
}

#[rstest]
#[case::offline_ingress(|evidence: &mut Evidence| evidence.machines.values_mut().for_each(|limits| limits.availability = Availability::Unreachable), |workload| PlacementConflict::Unreachable {
    workload, machine: literal!(Name, "web"), destination: "machine:web".to_owned(),
})]
#[case::stopped_backend(|evidence: &mut Evidence| evidence.running.clear(), |workload| PlacementConflict::Count { workload, copies: 1, assigned: 0 })]
fn publishing_requires_a_running_backend_and_an_available_ingress(#[case] change: fn(&mut Evidence), #[case] refusal: fn(Address) -> PlacementConflict) -> Result<(), Failure> {
    let (open, mut before) = publish_shop("web", r#""machine:web""#)?;
    let published = choosing(&open, "route:example.com", before.clone())??;
    change(&mut before);
    let admitted = published.admit(&before).result;
    let planned = choosing(&open, "route:example.com", before)?.map(drop);
    let expected = refusal("app:shop/process:web".parse()?);
    let conflicts = |outcome| match outcome {
        Err(PlanError::Conflicts(conflicts)) => conflicts.into_iter().collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    assert_eq!([planned, admitted].map(conflicts), [vec![expected.clone()], vec![expected]]);
    Ok(())
}

// --- [DEPENDENCIES]

#[property_test(config = ProptestConfig::with_cases(64))]
fn selection_includes_all_processes_of_chosen_and_missing_apps(#[strategy = releases()] release: Release) {
    let (deployment, after) = release.applied()?;
    let processes = release.apps(&deployment.changing).flat_map(processes).collect::<BTreeSet<_>>();
    let selected = after.selection.0.keys().filter(|address| matches!(address.kind(), Kind::App | Kind::Process) && is_included(&after, address));
    prop_assert_eq!(selected.cloned().collect::<BTreeSet<_>>(), &deployment.changing | &processes, "for {}\n{}", release.chosen, after.selection);
    let placed = hosts(&after);
    prop_assert_eq!(processes.iter().filter(|process| !placed.contains_key(*process)).collect::<Vec<_>>(), Vec::<&Address>::new(), "processes without a machine");
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn selection_includes_missing_and_exclusively_owned_resources(#[strategy = releases()] release: Release) {
    let (deployment, after) = release.applied()?;
    for held in release.apps(&(&deployment.running | &deployment.changing)).flat_map(holds) {
        let holders = release.backend.document.apps.iter().filter(|app| holds(app).any(|other| other == held)).map(|app| Address::from(&app.id)).collect::<BTreeSet<_>>();
        let joins = !deployment.existing.contains(&held) || holders.is_subset(&deployment.changing);
        prop_assert_eq!(is_included(&after, &held), joins, "{} held by {:?}\n{}", held, holders, after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn app_dependencies_are_supplied_or_required(#[strategy = releases()] release: Release) {
    let (deployment, after) = release.applied()?;
    prop_assert_eq!(&after.refused, &BTreeMap::new());
    for app in release.apps(&deployment.changing) {
        let is_ready = |address: &Address| is_included(&after, address) || deployment.existing.contains(address) && after.selection.role(address) == Some(Role::Required);
        let used = reached(View { document: &release.backend.document, environment: Some(&release.backend.environment) }, app, &after)?;
        let helpers = service_dependencies(&after).filter(|(served, _)| used.contains(served)).map(|(_, helper)| helper);
        let missing = used.iter().cloned().chain(helpers).filter(|address| !is_ready(address)).collect::<Vec<_>>();
        prop_assert_eq!(missing, Vec::new(), "used by {}\n{}", app.id, after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn relays_and_proxies_follow_the_resources_they_serve(#[strategy = releases()] release: Release) {
    let (deployment, after) = release.applied()?;
    for (helper, served) in grouped::<_, _, BTreeSet<_>>(service_dependencies(&after).map(|(served, helper)| (helper, [served]))) {
        let changes = !deployment.existing.contains(&helper) || served.iter().any(|address| is_included(&after, address));
        prop_assert_eq!(is_included(&after, &helper), changes, "{} serves {:?}\n{}", helper, served, after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn resource_and_server_changes_affect_running_consumers(#[strategy = releases()] release: Release) {
    let (deployment, after) = release.applied()?;
    let shared = after.resources.instances.iter().filter(|instance| instance.shares.iter().any(|share| is_included(&after, &share.owner)));
    let servers = shared.map(Instance::address).collect::<BTreeSet<_>>();
    for app in release.apps(&(&deployment.running - &deployment.changing)) {
        let is_touched =
            reached(View { document: &release.backend.document, environment: Some(&release.backend.environment) }, app, &after)?.iter().any(|used| is_included(&after, used) || servers.contains(used));
        prop_assert_eq!(after.selection.role(&Address::from(&app.id)), is_touched.then_some(Role::Affected), "{}\n{}", app.id, after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn unselected_workloads_keep_their_allocations(#[strategy = releases()] release: Release) {
    let (deployment, after) = release.applied()?;
    let [left, before] = [hosts(&after), deployment.evidence.running.clone()].map(|mut workloads| {
        workloads.retain(|workload, _| !is_included(&after, workload));
        workloads
    });
    prop_assert_eq!(left, before, "beside {:?}", deployment.changing);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn process_selection_expands_only_for_an_absent_app(#[strategy = releases()] release: Release) {
    let Backend { document, environment } = &release.backend;
    let web = release.chosen.child(Segment::Process(literal!(Name, "web")));
    let included = |chosen: &Address, evidence| {
        let after = changed(document, environment, Change { chosen: Some(nebts![chosen.clone()]), .. }, evidence)?;
        let included = after.selection.0.into_iter().filter(|(address, member)| member.role == Role::Included && address.kind() != Kind::Route);
        Ok::<_, PlanError>(included.map(|(address, _)| address).collect::<BTreeSet<_>>())
    };
    let refused = |error: PlanError| TestCaseError::fail(format!("{error:?}"));
    let before = solved(document, environment, observed(environment)).map_err(refused)?;
    let proxies = service_dependencies(&before).filter(|(served, _)| *served == web).map(|(_, proxy)| proxy);
    prop_assert_eq!(included(&web, deployed(&before, observed(environment))).map_err(refused)?, iter::chain([web.clone()], proxies).collect::<BTreeSet<_>>(), "while everything runs");
    prop_assert_eq!(included(&web, observed(environment)).map_err(refused)?, included(&release.chosen, observed(environment)).map_err(refused)?, "while nothing runs");
}

#[test]
fn an_app_leaves_the_shared_filesystem_of_its_volume_behind() -> Result<(), Failure> {
    let apps = [web_app("shop", "", r#"{"mounts":{"/media":"volume:files"}}"#)];
    let mut document = decode(&backend("", &["web", "box"], &apps, r#","volumes":[{"id":"volume:files"}]"#))?;
    let environment = document.environments.first_mut().ok_or(Failure::Missing("environment"))?;
    let (disk, media) = (Disk { id: "disk:media".parse()?, on: "machine:box".parse()?, .. }, "shared-filesystem:media".parse::<Id<{ Kind::SharedFilesystem }>>()?);
    environment.volumes.iter_mut().for_each(|volume| volume.storage = Some(media.clone().into()));
    environment.shared_filesystems.push(SharedFilesystem { id: media.clone(), source: Source::Nfs { disk: disk.id.clone() }, .. });
    environment.disks.push(disk);
    let dependencies = placed(&document, target(&document)?, &NativeNames::default()).map_err(PlanError::Refused)?.dependencies;
    let media = Address::from(&media);
    let links = dependencies.links().iter().filter(|link| [&link.from, &link.to].contains(&&media)).map(|link| (link.from.clone(), link.relation, link.to.clone())).collect::<Vec<_>>();
    assert_eq!(links, [("volume:files".parse()?, Relation::Uses, media.clone()), (media.clone(), Relation::RunsOn, "machine:box".parse()?)]);
    let selection = dependencies.select(&Change { chosen: Some(nebts!["app:shop".parse()?]), removed: true }, &Evidence::default())?;
    assert_eq!([&"app:shop".parse()?, &media].map(|address| selection.role(address)), [Some(Role::Included), None], "{selection}");
    Ok(())
}

// --- [TARGETS]

#[rstest]
#[case::app(
    Target::Component, "app:shop", &["app:api/process:web", "app:shop/process:migrate", "app:shop/process:web", "app:shop/process:worker", "container:search"],
    &["main-app-api-db", "main-app-shop-db"]
)]
#[case::process(Target::Component, "app:shop/process:web", &["app:api/process:web", "app:shop/process:migrate", "app:shop/process:web"], &["main-app-api-db", "main-app-shop-db"])]
#[case::called_process(Target::Component, "app:api/process:web", &["app:api/process:web"], &["main-app-api-db"])]
#[case::database(Target::Component, "app:shop/database:db", &[], &["main-app-shop-db"])]
#[case::command_beside_an_app(Target::Command, "app:shop", &[], &["main-app-shop-db"])]
#[case::command_in_place_of_a_process(Target::Command, "app:shop/process:worker", &[], &["main-app-shop-db"])]
fn a_target_brings_what_it_needs_to_run(#[case] target: fn(Address) -> Target, #[case] address: Address, #[case] programs: &[&str], #[case] servers: &[&str]) -> Result<(), Failure> {
    let shop = r#"{"id":"app:shop","source":{"node":{"path":"shop"}},"resources":{"db":{"postgres":{}},"api":{"process":"app:api/process:web"}},"processes":{
        "migrate":{"run":"release"},"web":{"env":{"BLOG":{"output":{"from":"app:blog/process:web","field":"publicUrl"}}}},
        "worker":{"after":["app:shop/process:web"],"env":{"SEARCH":{"output":{"from":"container:search","field":"host"}}}}}}"#;
    let apps = [shop.to_owned(), web_app("api", DB, r#"{"port":8080}"#), web_app("blog", DB, r#"{"port":8081}"#)].join(",");
    let containers = r#"[{"id":"container:search","image":"busybox:1.37.0","port":7700},{"id":"container:mail","image":"busybox:1.37.0"}]"#;
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"studio","apps":[{apps}],"local":{{"containers":{containers}}}}}"#))?;
    let whole = Intent::local(&document, Manager::LOCAL, &NativeNames::default()).map_err(PlanError::Refused)?;
    let selected = whole.select(&BTreeSet::from([target(address.clone())]))?;
    let running = selected.processes.iter().map(|run| Address::from(&run.process)).chain(selected.resources.containers.iter().map(|container| Address::from(&container.id)));
    let running = running.map(|program| program.to_string()).collect::<BTreeSet<_>>();
    let served = selected.resources.instances.iter().map(|instance| instance.name.to_string()).collect::<BTreeSet<_>>();
    let [want_running, want_served] = [programs, servers].map(|names| names.iter().map(ToString::to_string).collect::<BTreeSet<_>>());
    assert_eq!((&running, &served), (&want_running, &want_served), "{address}");
    let linked = selected.dependencies.links().iter().flat_map(|link| [&link.from, &link.to]).filter(|end| matches!(end.kind(), Kind::Process | Kind::Container));
    assert_eq!(&linked.map(ToString::to_string).collect::<BTreeSet<_>>() - &running, BTreeSet::new(), "programs outside the selection of {address} that its order names");
    Ok(())
}

#[test]
fn a_local_daemon_waits_for_the_container_whose_port_it_is_given() -> Result<(), Failure> {
    let output = |field: &str| format!(r#"{{"output":{{"from":"container:search","field":"{field}"}}}}"#);
    let daemons = format!(r#"[{{"id":"daemon:sync","command":["sync"],"env":{{"SEARCH":{}}}}},{{"id":"daemon:open","command":["open"],"env":{{"PAGE":{}}}}}]"#, output("url"), output("publicUrl"));
    let containers = r#"[{"id":"container:search","image":"busybox:1.37.0","port":7700}]"#;
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"studio","local":{{"containers":{containers},"daemons":{daemons}}}}}"#))?;
    let dependencies = Intent::local(&document, Manager::LOCAL, &NativeNames::default()).map_err(PlanError::Refused)?.dependencies;
    let search = "container:search".parse::<Address>()?;
    for daemon in ["daemon:sync", "daemon:open"] {
        assert_eq!(dependencies.awaited(&daemon.parse()?).collect::<Vec<_>>(), [&search], "{daemon}");
    }
    Ok(())
}

#[test]
fn a_command_names_what_every_process_of_its_app_reads() -> Result<(), Failure> {
    let shop = r#"{"id":"app:shop","source":{"node":{"path":"shop"}},"env":{"SEARCH":{"output":{"from":"container:search","field":"url"}}},"processes":{
        "web":{"env":{"BLOG":{"output":{"from":"app:blog/process:web","field":"publicUrl"}}}}}}"#;
    let apps = [shop.to_owned(), web_app("blog", "", r#"{"port":8081}"#)].join(",");
    let containers = r#"[{"id":"container:search","image":"busybox:1.37.0","port":7700}]"#;
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"studio","apps":[{apps}],"local":{{"containers":{containers}}}}}"#))?;
    let dependencies = Intent::local(&document, Manager::LOCAL, &NativeNames::default()).map_err(PlanError::Refused)?.dependencies;
    let named = |program: &str| Ok::<_, Failure>(dependencies.references(&program.parse()?).map(ToString::to_string).collect::<BTreeSet<_>>());
    let search = "container:search".to_owned();
    assert_eq!((named("app:shop")?, named("app:shop/process:web")?), (BTreeSet::from([search.clone()]), BTreeSet::from([search, "app:blog/process:web".to_owned()])));
    Ok(())
}

// --- [REMOVAL]

#[property_test(config = ProptestConfig::with_cases(64))]
fn callers_and_queue_senders_block_removal(#[strategy = releases()] release: Release) {
    let Release { backend: Backend { document, .. }, chosen, .. } = &release;
    let (going, staying): (Vec<_>, Vec<_>) = document.apps.iter().partition(|app| Address::from(&app.id) == *chosen);
    let received = going.into_iter().flat_map(requests).filter(|(_, request)| matches!(request, Request::Receive(_))).map(|(queue, _)| queue).collect::<BTreeSet<_>>();
    let users = staying.into_iter().filter(|app| requests(app).any(|(address, _)| chosen.contains(&address) || received.contains(&address)));
    let user = |conflict| if let PlacementConflict::Stranded(link) = conflict { Some(Address::from(link.from.root().clone())) } else { None };
    let refused = match release.removed()?.1 {
        Err(PlanError::Conflicts(conflicts)) => conflicts.into_iter().map(user).collect(),
        removed => removed.map(|_| Some(BTreeSet::new()))?,
    };
    prop_assert_eq!(refused, Some(users.map(|app| Address::from(&app.id)).collect::<BTreeSet<_>>()), "apps that still use {}", chosen);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn removal_drops_only_owned_processes_and_caches(#[strategy = departures()] release: Release) {
    let (before, after) = release.removed()?;
    let after = after?;
    let is_own = |address: &Address| release.chosen.contains(address);
    let caches = before.resources.instances.iter().filter(|instance| instance.category == ServiceKind::Resource(ResourceKind::Cache) && instance.declared.is_none());
    let caches = caches.filter(|instance| instance.shares.iter().all(|share| is_own(&share.owner))).map(Instance::address).collect::<BTreeSet<_>>();
    let proxies = before.resources.instances.iter().filter(|instance| instance.category == ServiceKind::ReverseProxy).map(Instance::address).collect::<BTreeSet<_>>();
    let [mut kept, mut left] = [&before, &after].map(hosts);
    kept.retain(|workload, _| !is_own(workload) && !caches.contains(workload) && !proxies.contains(workload));
    left.retain(|workload, _| !proxies.contains(workload));
    prop_assert_eq!(left, kept, "workloads after {} is gone", release.chosen);
    let resources = |placement: &Placement| placement.resources.instances.iter().flat_map(|instance| instance.shares.iter().map(|share| (instance.address(), share.owner.clone()))).collect();
    let (mut stored, left): (BTreeSet<_>, BTreeSet<_>) = (resources(&before), resources(&after));
    stored.retain(|(_, resource)| !is_own(resource) || resource.kind() != Kind::Cache);
    prop_assert_eq!(left, stored, "resources after {} is gone", release.chosen);
}
