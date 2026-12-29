use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::nebts;
use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy, TestCaseError, any, prop_assert_eq};
use proptest::{property_test, sample::select};
use rstest::rstest;
use zirbana::hosting::{ResourceKind, ServiceKind, Workload};
use zirbana::literal;
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::{Address, Kind, ProcessReference, Segment};
use zirbana::resource::postgres::Postgres;
use zirbana::resource::{Request, queue};
use zirbana::values::View;
use zirbana::{app::App, daemon::OUTBOX_RELAY, errors::grouped};
use zirbana_placement::PlanError;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::placement::{Intent, Placement, placed};
use zirbana_placement::resources::Os;
use zirbana_placement::scheduling::Evidence;
use zirbana_placement::selection::{Change, Role, Target};
use zirbana_placement::services::{Instance, NativeNames};
use zirbana_placement_tests::{Backend, backends, changed, deployed, observed, solved};
use zirbana_project_tests::decode;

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

    fn apply(&self, deployment: &Deployment) -> Result<Placement, PlanError> {
        changed(&self.backend.document, &self.backend.environment, Change { chosen: Some(nebts![self.chosen.clone()]), .. }, deployment.evidence.clone())
    }

    fn applied(&self) -> Result<(Deployment, Placement), TestCaseError> {
        let deployment = self.deployed()?;
        self.fits(&deployment)?.ok_or_else(|| TestCaseError::reject("dependencies require different machines"))?;
        let after = self.apply(&deployment)?;
        Ok((deployment, after))
    }

    fn fits(&self, Deployment { running, changing, evidence, .. }: &Deployment) -> Result<bool, Failure> {
        let called = self.apps(changing).flat_map(calls).filter(|called| running.contains(called));
        let web = Segment::Process(literal!(Name, "web"));
        let machines = called.map(|app| evidence.running.get(&app.child(web.clone())).into_iter().flat_map(BTreeMap::keys).collect::<BTreeSet<_>>());
        let share_a_machine = machines.reduce(|shared, on| &shared & &on).is_none_or(|shared| !shared.is_empty());

        let servers = placed(&self.backend.document, &self.backend.environment, &NativeNames::default()).map_err(PlanError::Refused)?.resources.instances;
        let bindings = Bindings::new(&servers);
        let joined = running | changing;
        let is_joined = |address: &Address| joined.iter().any(|app| app.contains(address));
        let sent = servers.iter().flat_map(|server| server.shares.iter().map(move |share| (server, share))).filter(|(_, share)| is_joined(&share.owner));
        let sent = sent.flat_map(|(server, share)| share.kind.messages().filter_map(|message| Some([server.address(), bindings.work_database(&message.name)?.0.address()])));
        let sent = sent.collect::<Vec<_>>();
        let fixed = |server: &Address| evidence.retained.get(server).or_else(|| self.pinned_machine(server));
        let beside = |server: &Address| {
            let mut group = BTreeSet::from([server.clone()]);
            while let Some(other) = sent.iter().find(|pair| pair.iter().any(|end| group.contains(end)) && !pair.iter().all(|end| group.contains(end))) {
                group.extend(other.iter().cloned());
            }
            group
        };
        let is_apart = |server: &Address| beside(server).iter().filter_map(fixed).collect::<BTreeSet<_>>().len() > 1;
        Ok(share_a_machine && !sent.iter().flatten().any(is_apart))
    }

    fn pinned_machine(&self, workload: &Address) -> Option<&Name> {
        let workload = Workload::Declared(workload.clone());
        Some(self.backend.environment.place.iter().find(|row| row.workload == workload)?.on.as_ref()?.first().name())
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

fn arrivals() -> impl Strategy<Value = Release> {
    releases().prop_flat_map(|release| {
        let (machines, apps) = (release.backend.environment.machines.len(), release.backend.document.apps.len());
        (Just(release), vec(0..machines, apps)).prop_map(|(mut release, machines)| {
            if let Some((last, others)) = release.backend.document.apps.split_last_mut() {
                let web = |app: &App| Some((Key::try_new(app.id.name().as_ref()).ok()?, Request::Process(ProcessReference { app: app.id.clone(), process: literal!(Name, "web") })));
                let receiver = others.iter().flat_map(|app| &app.resources).find_map(|(key, request)| Some((key, request.try_as_receive_ref()?)));
                let sender = receiver.map(|(key, receive)| {
                    let database = literal!(Key, "db");
                    let queue::Received { name, retention, message, options } = receive.queue.clone();
                    let queue = queue::Queue { name: Some(name), retention, message, options, database: Some(database.clone()) };
                    [(database, Request::Postgres(Postgres { .. })), (key.clone(), Request::Queue(queue))]
                });
                last.resources.extend(others.iter().filter_map(web).chain(sender.into_iter().flatten()));
                release.earlier = others.iter().map(|app| Address::from(&app.id)).zip(machines).collect();
                release.chosen = Address::from(&last.id);
            }
            release
        })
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
    instances.iter().filter_map(|instance| Some((instance, instance.placed.machine()?))).flat_map(move |(instance, machine)| {
        let relay = Address::from(machine).child(Segment::Daemon(literal!(Name, OUTBOX_RELAY)));
        let relayed = instance.shares.iter().filter(|share| share.kind.messages().next().is_some()).map(move |share| (share.owner.clone(), relay.clone()));
        let beside = instances.iter().filter(move |other| other.category == ServiceKind::ReverseProxy && other.placed.machine() == Some(machine));
        let proxied = beside.filter(move |_| instance.category == ServiceKind::Resource(ResourceKind::Bucket)).map(move |proxy| (instance.address(), proxy.address()));
        relayed.chain(proxied)
    })
}

fn uses(view: View<'_>, app: &App, placement: &Placement) -> Result<BTreeSet<Address>, Failure> {
    let bindings = Bindings::new(&placement.resources.instances);
    let reached = bindings.resolve(view, app).map(|(key, connection, binding)| {
        let address = connection.request.address(&app.id, key);
        let services = match binding? {
            Binding::Process(_) | Binding::Endpoint(_) | Binding::Granted(_) => [None, None],
            Binding::Service(service) => [Some((service.instance, service.share)), bindings.work_database(&address)],
        };
        Ok(iter::once(address).chain(services.into_iter().flatten().flat_map(|(instance, share)| [instance.address(), share.owner.clone()])))
    });
    let reached = reached.collect::<Result<Vec<_>, Failure>>()?.into_iter().flatten().collect::<BTreeSet<_>>();
    let dependencies = service_dependencies(placement).filter(|(served, _)| reached.contains(served)).map(|(_, dependency)| dependency);
    Ok(reached.iter().cloned().chain(dependencies).collect())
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

fn publish_shop(machine: &str) -> Result<(Document, Evidence), Failure> {
    let apps = [web_app("shop", "", r#"{"port":3000}"#)];
    let place = format!(r#","place":[{{"workload":"app:shop/process:web","on":"machine:{machine}"}}]"#);
    let entry = r#","ingress":{"machine":"machine:web","addresses":["203.0.113.7"]},"zone":{"cloudflare.zone":{"id":"zone:example.com"}},"routes":[{"target":"app:shop/process:web"}]"#;
    let stated = |routes: &str| decode(&backend("", &["box", "web"], &apps, &format!("{place}{routes}")));
    let closed = stated("")?;
    let machines = observed(target(&closed)?);
    let before = deployed(&choosing(&closed, "app:shop", machines.clone())??, machines);
    Ok((stated(entry)?, before))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REACHABILITY]

#[property_test(config = ProptestConfig::with_cases(64))]
fn deployment_requires_colocated_dependencies(#[strategy = arrivals()] release: Release) {
    let deployment = release.deployed()?;
    let is_placed = match release.apply(&deployment) {
        Err(PlanError::Conflicts(_)) => false,
        placement => placement?.refused.is_empty(),
    };
    prop_assert_eq!(is_placed, release.fits(&deployment)?, "{} beside {:?} on {:?}", release.chosen, deployment.running, deployment.evidence.running);
}

#[rstest]
#[case::on_the_machine_of_the_receiver("box", &["app:api"], None)]
#[case::on_another_machine("far", &["app:api"], Some("instance:main-app-blog-mail"))]
#[case::on_another_machine_where_its_database_runs_already("far", &["app:api", "app:shop"], Some("instance:main-app-blog-mail"))]
fn shared_server_must_reach_the_queue_receiver(#[case] server: &str, #[case] earlier: &[&str], #[case] unreachable: Option<&str>) -> Result<(), Failure> {
    let place = format!(r#""place":[{{"workload":"app:blog/process:web","on":"machine:box"}},{{"workload":"instance:primary","on":"machine:{server}"}}]"#);
    let instances = r#""instances":[{"service":"postgres","id":"instance:primary","serves":["app:api","app:shop"]}]"#;
    let network = r#""networks":[{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[{"cidr":"10.30.1.0/24","machines":["machine:box","machine:far"]}]}]"#;
    let stated = |shop: &str| {
        let apps = [app("api", DB), app("blog", r#""mail":{"receive":{"queue":{"name":"mail"}}}"#), app("shop", shop)];
        decode(&backend("", &["box", "far"], &apps, &format!(",{instances},{place},{network}")))
    };
    let (silent, sending) = (stated(DB)?, stated(r#""db":{"postgres":{}},"mail":{"queue":{"name":"mail"}}"#)?);
    let machines = observed(target(&silent)?);
    let mut steered = machines.clone();
    steered.machines.iter_mut().filter(|(name, _)| name.as_ref() == "far").for_each(|(_, limits)| limits.incompatible = "instance:main-app-blog-mail".parse().into_iter().collect());
    let before = deployed(&choosing(&silent, "app:blog", steered)??, machines.clone());
    let before = earlier.iter().try_fold(before, |evidence, app| Ok::<_, Failure>(deployed(&choosing(&silent, app, evidence)??, machines.clone())))?;
    assert_eq!(unreached(choosing(&sending, "app:shop", before)?)?.as_deref(), unreachable, "the server of the shop is on {server}, the queue on box, and {earlier:?} ran before");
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
#[case::beside_a_sender("desk", None)]
#[case::away_from_a_sender("office", Some("app:blog/database:db"))]
fn queue_move_preserves_colocation_with_unchanged_senders(#[case] next: &str, #[case] before: Option<&str>) -> Result<(), Failure> {
    let instances =
        r#""instances":[{"service":"postgres","id":"instance:near","serves":["app:shop","app:blog","app:desk"]},{"service":"postgres","id":"instance:far","serves":["app:api","app:office"]}]"#;
    let place = r#""place":[{"workload":"instance:near","on":"machine:box"},{"workload":"instance:far","on":"machine:away"}]"#;
    let stated = |receiver: &str| {
        let apps = ["api", "blog", "desk", "office", "shop"].map(|name| match name {
            "shop" => app(name, r#""db":{"postgres":{}},"mail":{"queue":{"name":"mail"}}"#),
            _ if name == receiver => app(name, r#""db":{"postgres":{}},"mail":{"receive":{"queue":{"name":"mail"}}}"#),
            _ => app(name, DB),
        });
        decode(&backend("", &["box", "away"], &apps, &format!(",{instances},{place}")))
    };
    let (earlier, moved) = (stated("blog")?, stated(next)?);
    let environment = target(&earlier)?;
    let deployment = deployed(&solved(&earlier, environment, observed(environment))?, observed(environment));
    let [sender, former, after] = ["app:shop/database:db", "app:blog/database:db", &format!("app:{next}/database:db")].map(str::parse::<Address>);
    let (sender, former) = (sender?, former?);
    let messages = [sender.clone(), former].map(|holder| (holder, BTreeSet::from(["mail".to_owned()])));
    let refused = match choosing(&moved, &format!("app:{next}"), Evidence { messages: messages.into(), ..deployment })? {
        Err(PlanError::Conflicts(conflicts)) => conflicts.into_iter().collect(),
        placement => placement.map(|_| Vec::new())?,
    };
    let before = before.map(str::parse::<Address>).transpose()?;
    let wanted = before.map(|before| Ok::<_, Failure>(PlacementConflict::Parted { queue: "queue:mail".parse()?, sender, machine: "box".parse()?, before: Some(before), after: after? }));
    assert_eq!(refused, Vec::from_iter(wanted.transpose()?), "{next} receives the queue in place of blog, and the shop stays on box");
    Ok(())
}

#[rstest]
#[case::with_its_app("app:shop")]
#[case::alone("route:example.com")]
fn ingress_must_reach_the_running_process(#[case] chosen: &str) -> Result<(), Failure> {
    let (open, before) = publish_shop("box")?;
    assert_eq!(unreached(choosing(&open, chosen, before)?)?.as_deref(), Some("machine:web"), "{chosen} with the shop on box and the ingress on web");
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
    let refusal = |evidence: &Evidence| match placement.admit(&document, environment, evidence).result {
        Err(PlanError::Conflicts(conflicts)) => conflicts.into_iter().next(),
        _ => None,
    };
    before.running.entry(volume.clone()).or_default().insert(other.clone(), 1);
    assert_matches!(refusal(&before), Some(PlacementConflict::Unsuitable { workload, machine, .. }) if workload == volume && machine == other);
    before.retained.insert(volume.clone(), other);
    let process = "app:shop/process:web".parse::<Address>()?;
    assert_eq!(refusal(&before), Some(PlacementConflict::Unreachable { workload: process, machine: literal!(Name, "web"), destination: volume.to_string() }));
    Ok(())
}

#[rstest]
#[case::offline_ingress(|evidence: &mut Evidence| evidence.machines.values_mut().for_each(|limits| limits.available = false), |workload| PlacementConflict::Unreachable {
    workload, machine: literal!(Name, "web"), destination: "machine:web".to_owned(),
})]
#[case::stopped_backend(|evidence: &mut Evidence| evidence.running.clear(), |workload| PlacementConflict::Count { workload, copies: 1, assigned: 0 })]
fn publishing_requires_a_running_backend_and_an_available_ingress(#[case] change: fn(&mut Evidence), #[case] refusal: fn(Address) -> PlacementConflict) -> Result<(), Failure> {
    let (open, mut before) = publish_shop("web")?;
    let published = choosing(&open, "route:example.com", before.clone())??;
    change(&mut before);
    let admitted = published.admit(&open, target(&open)?, &before).result;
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
        let missing =
            uses(View { document: &release.backend.document, environment: Some(&release.backend.environment) }, app, &after)?.into_iter().filter(|address| !is_ready(address)).collect::<Vec<_>>();
        prop_assert_eq!(missing, Vec::new(), "used by {}\n{}", app.id, after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn relays_and_proxies_follow_the_resources_they_serve(#[strategy = releases()] release: Release) {
    let (_, after) = release.applied()?;
    for (helper, served) in grouped::<_, _, BTreeSet<_>>(service_dependencies(&after).map(|(served, helper)| (helper, [served]))) {
        prop_assert_eq!(is_included(&after, &helper), served.iter().any(|address| is_included(&after, address)), "{} serves {:?}\n{}", helper, served, after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn resource_and_server_changes_affect_running_consumers(#[strategy = releases()] release: Release) {
    let (deployment, after) = release.applied()?;
    let shared = after.resources.instances.iter().filter(|instance| instance.shares.iter().any(|share| is_included(&after, &share.owner)));
    let servers = shared.map(Instance::address).collect::<BTreeSet<_>>();
    for app in release.apps(&(&deployment.running - &deployment.changing)) {
        let is_touched =
            uses(View { document: &release.backend.document, environment: Some(&release.backend.environment) }, app, &after)?.iter().any(|used| is_included(&after, used) || servers.contains(used));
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
    let running = deployed(&solved(document, environment, observed(environment))?, observed(environment));
    prop_assert_eq!(included(&web, running)?, BTreeSet::from([web.clone()]), "while everything runs");
    prop_assert_eq!(included(&web, observed(environment))?, included(&release.chosen, observed(environment))?, "while nothing runs");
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
    let whole = Intent::local(&document, Os::Linux, &NativeNames::default()).map_err(PlanError::Refused)?;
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
    let dependencies = Intent::local(&document, Os::Linux, &NativeNames::default()).map_err(PlanError::Refused)?.dependencies;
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
    let dependencies = Intent::local(&document, Os::Linux, &NativeNames::default()).map_err(PlanError::Refused)?.dependencies;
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
    let mut kept = hosts(&before);
    kept.retain(|workload, _| !is_own(workload) && !caches.contains(workload));
    prop_assert_eq!(hosts(&after), kept, "workloads after {} is gone", release.chosen);
    let resources = |placement: &Placement| placement.resources.instances.iter().flat_map(|instance| instance.shares.iter().map(|share| (instance.address(), share.owner.clone()))).collect();
    let (mut stored, left): (BTreeSet<_>, BTreeSet<_>) = (resources(&before), resources(&after));
    stored.retain(|(_, resource)| !is_own(resource) || resource.kind() != Kind::Cache);
    prop_assert_eq!(left, stored, "resources after {} is gone", release.chosen);
}
