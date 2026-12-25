use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::nebts;
use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy, TestCaseError, any, prop_assert_eq};
use proptest::property_test;
use proptest::sample::select;
use rstest::rstest;
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::hosting::{ResourceKind, ServiceKind, Workload};
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::{Address, Kind, ProcessReference};
use zirbana::resource::Request;
use zirbana::resource::postgres::Postgres;
use zirbana::resource::queue::{Queue, Received, Role as QueueRole};
use zirbana_placement::PlanError;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::placement::{Placement, placed};
use zirbana_placement::scheduling::Evidence;
use zirbana_placement::selection::{Change, Role};
use zirbana_placement::services::{Instance, NativeNames};
use zirbana_placement_tests::{Backend, backends, changed, deployed, observed, solved};
use zirbana_project_tests::decode;

use crate::{Failure, app, backend};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Release {
    backend: Backend,
    earlier: Vec<(Address, usize)>,
    chosen: Address,
    lists_resources: bool,
}

struct Standing {
    running: BTreeSet<Address>,
    existing: BTreeSet<Address>,
    changing: BTreeSet<Address>,
    evidence: Evidence,
}

impl Release {
    fn deployed(&self) -> Result<Standing, Failure> {
        let Backend { document, environment } = &self.backend;
        let (mut evidence, mut running) = (observed(environment), BTreeSet::new());
        let servers = placed(document, environment, &NativeNames::default()).map_err(PlanError::Refused)?.resources.instances;
        let processes = document.apps.iter().flat_map(|app| app.processes().map(move |(name, _)| Address::from(&ProcessReference { app: app.id.clone(), process: name.clone() })));
        let free = processes.chain(servers.iter().map(Instance::address)).filter(|workload| self.row(workload).is_none()).collect::<BTreeSet<_>>();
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
        Ok(Standing { running, existing, changing, evidence })
    }

    fn apply(&self, standing: &Standing) -> Result<Placement, PlanError> {
        changed(&self.backend.document, &self.backend.environment, Change { chosen: Some(nebts![self.chosen.clone()]), .. }, standing.evidence.clone())
    }

    fn applied(&self) -> Result<(Standing, Placement), TestCaseError> {
        let standing = self.deployed()?;
        if !self.fits(&standing)? {
            return Err(TestCaseError::reject("what the change needs on one machine already runs on several"));
        }
        let after = self.apply(&standing)?;
        Ok((standing, after))
    }

    fn fits(&self, Standing { running, changing, evidence, .. }: &Standing) -> Result<bool, Failure> {
        let called = self.apps(changing).flat_map(calls).filter(|called| running.contains(called));
        let called = called.map(|app| Ok(evidence.running.get(&format!("{app}/process:web").parse()?).into_iter().flat_map(BTreeMap::keys).collect::<BTreeSet<_>>()));
        let called = called.collect::<Result<Vec<_>, Failure>>()?;
        let share_a_machine = called.iter().cloned().reduce(|shared, on| &shared & &on).is_none_or(|shared| !shared.is_empty());

        let servers = placed(&self.backend.document, &self.backend.environment, &NativeNames::default()).map_err(PlanError::Refused)?.resources.instances;
        let bindings = Bindings::new(&servers);
        let joined = running | changing;
        let is_joined = |address: &Address| joined.iter().any(|app| app.contains(address));
        let sent = servers.iter().flat_map(|server| server.shares.iter().map(move |share| (server, share))).filter(|(_, share)| is_joined(&share.owner));
        let sent = sent.flat_map(|(server, share)| share.kind.messages().filter_map(|message| Some([server.address(), bindings.work_database(&message.name)?.0.address()])));
        let sent = sent.collect::<Vec<_>>();
        let fixed = |server: &Address| evidence.retained.get(server).or_else(|| self.row(server));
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

    fn row(&self, workload: &Address) -> Option<&Name> {
        let row = self.backend.environment.place.iter().find(|row| row.workload == Workload::Declared(workload.clone()));
        row.and_then(|row| Some(row.on.as_ref()?.first().name()))
    }

    fn removed(&self) -> Result<(Placement, Result<Placement, PlanError>), Failure> {
        let Backend { document, environment } = &self.backend;
        let before = solved(document, environment, observed(environment))?;
        let evidence = deployed(&before, observed(environment));
        Ok((before, changed(document, environment, Change { chosen: Some(nebts![self.chosen.clone()]), removed: true }, evidence)))
    }

    fn apps(&self, named: &BTreeSet<Address>) -> impl Iterator<Item = &App> { self.backend.document.apps.iter().filter(|app| named.contains(&Address::from(&app.id))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
                let web = |app: &App| Some((Key::try_new(app.id.name().to_string()).ok()?, Request::Process(ProcessReference { app: app.id.clone(), process: "web".parse().ok()? })));
                let received = others.iter().flat_map(|app| app.resources.iter()).find(|(_, request)| request.queue_role() == Some(QueueRole::Receiver));
                let sent = received.into_iter().filter_map(|(key, request)| {
                    let (Request::Receive(receive), database) = (request, Key::try_new("db").ok()?) else { return None };
                    let Received { name, retention, message, options } = receive.queue.clone();
                    let queue = Queue { name: Some(name), retention, message, options, database: Some(database.clone()) };
                    Some([(database, Request::Postgres(Postgres { .. })), (key.clone(), Request::Queue(queue))])
                });
                last.resources.extend(others.iter().filter_map(web).chain(sent.flatten()));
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
            others.iter_mut().for_each(|app| app.resources.retain(|_, request| !receives || request.queue_role() != Some(QueueRole::Sender)));
            release.chosen = Address::from(&last.id);
        }
        release
    })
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
            Binding::Service(service) =>
                iter::once((service.instance, service.share)).chain(bindings.work_database(&address)).flat_map(|(instance, share)| [instance.address(), share.owner.clone()]).collect(),
        };
        Ok(served.into_iter().chain([address]).collect::<Vec<_>>())
    });
    let reached = reached.collect::<Result<Vec<_>, Failure>>()?.into_iter().flatten().collect::<BTreeSet<_>>();
    let helping = helpers(placement)?.into_iter().filter(|(served, _)| reached.contains(served)).map(|(_, helper)| helper).collect();
    Ok(&reached | &helping)
}

fn is_included(placement: &Placement, address: &Address) -> bool { placement.selection.role(address) == Some(Role::Included) }

fn hosts(placement: &Placement) -> BTreeMap<Address, BTreeMap<Name, usize>> {
    grouped(placement.allocations().map(|allocation| (allocation.workload.clone(), [(allocation.machine.name().clone(), allocation.copies)])))
}

fn choosing(document: &Document, chosen: &str, evidence: Evidence) -> Result<Result<Placement, PlanError>, Failure> {
    let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
    Ok(changed(document, environment, Change { chosen: Some(nebts![chosen.parse()?]), .. }, evidence))
}

fn unreached(outcome: Result<Placement, PlanError>) -> Result<Option<String>, Failure> {
    match outcome {
        Err(PlanError::Conflicts(conflicts)) => Ok(conflicts.into_iter().find_map(|conflict| if let PlacementConflict::Unreachable { destination, .. } = conflict { Some(destination) } else { None })),
        placement => Ok(placement.map(|_| None)?),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_change_is_refused_exactly_when_what_it_needs_on_one_machine_already_runs_on_several(#[strategy = arrivals()] release: Release) {
    let standing = release.deployed()?;
    let is_placed = match release.apply(&standing) {
        Err(PlanError::Conflicts(_)) => false,
        placement => placement?.refused.is_empty(),
    };
    prop_assert_eq!(is_placed, release.fits(&standing)?, "{} beside {:?} on {:?}", release.chosen, standing.running, standing.evidence.running);
}

#[rstest]
#[case::on_the_machine_of_the_receiver("box", &["app:api"], None)]
#[case::on_another_machine("far", &["app:api"], Some("instance:main-app-blog-mail"))]
#[case::on_another_machine_where_its_database_runs_already("far", &["app:api", "app:shop"], Some("instance:main-app-blog-mail"))]
fn an_app_joins_a_running_server_only_where_its_messages_can_be_delivered(#[case] server: &str, #[case] earlier: &[&str], #[case] unreachable: Option<&str>) -> Result<(), Failure> {
    let place = format!(r#""place":[{{"workload":"app:blog/process:web","on":"machine:box"}},{{"workload":"instance:primary","on":"machine:{server}"}}]"#);
    let instances = r#""instances":[{"service":"postgres","id":"instance:primary","serves":["app:api","app:shop"]}]"#;
    let network = r#""networks":[{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[{"cidr":"10.30.1.0/24","machines":["machine:box","machine:far"]}]}]"#;
    let stated = |shop: &str| {
        let apps = [app("api", r#""db":{"postgres":{}}"#), app("blog", r#""mail":{"receive":{"queue":{"name":"mail"}}}"#), app("shop", shop)];
        decode(&backend("", &["box", "far"], &apps, &format!(",{instances},{place},{network}")))
    };
    let (silent, sending) = (stated(r#""db":{"postgres":{}}"#)?, stated(r#""db":{"postgres":{}},"mail":{"queue":{"name":"mail"}}"#)?);
    let machines = observed(silent.environments.first().ok_or(Failure::Missing("environment"))?);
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
fn a_database_outside_the_change_keeps_the_messages_it_holds(#[case] held: Option<Vec<&str>>, #[case] forwards: Option<&str>) -> Result<(), Failure> {
    let apps = [app("api", r#""db":{"postgres":{}}"#), app("blog", r#""mail":{"receive":{"queue":{"name":"mail"}}}"#), app("shop", r#""db":{"postgres":{}},"mail":{"queue":{"name":"mail"}}"#)];
    let document = decode(&backend("", &["box"], &apps, r#","instances":[{"service":"postgres","id":"instance:primary","serves":["app:api","app:shop"]}]"#))?;
    let machines = observed(document.environments.first().ok_or(Failure::Missing("environment"))?);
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
fn a_queue_moves_only_to_a_database_beside_the_senders_that_stay(#[case] next: &str, #[case] before: Option<&str>) -> Result<(), Failure> {
    let instances =
        r#""instances":[{"service":"postgres","id":"instance:near","serves":["app:shop","app:blog","app:desk"]},{"service":"postgres","id":"instance:far","serves":["app:api","app:office"]}]"#;
    let place = r#""place":[{"workload":"instance:near","on":"machine:box"},{"workload":"instance:far","on":"machine:away"}]"#;
    let stated = |receiver: &str| {
        let apps = ["api", "blog", "desk", "office", "shop"].map(|name| match name {
            "shop" => app(name, r#""db":{"postgres":{}},"mail":{"queue":{"name":"mail"}}"#),
            _ if name == receiver => app(name, r#""db":{"postgres":{}},"mail":{"receive":{"queue":{"name":"mail"}}}"#),
            _ => app(name, r#""db":{"postgres":{}}"#),
        });
        decode(&backend("", &["box", "away"], &apps, &format!(",{instances},{place}")))
    };
    let (earlier, moved) = (stated("blog")?, stated(next)?);
    let environment = earlier.environments.first().ok_or(Failure::Missing("environment"))?;
    let standing = deployed(&solved(&earlier, environment, observed(environment))?, observed(environment));
    let [sender, former, after] = ["app:shop/database:db", "app:blog/database:db", &format!("app:{next}/database:db")].map(str::parse::<Address>);
    let (sender, former) = (sender?, former?);
    let messages = [sender.clone(), former].map(|holder| (holder, BTreeSet::from(["mail".to_owned()])));
    let refused = match choosing(&moved, &format!("app:{next}"), Evidence { messages: messages.into(), ..standing })? {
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
fn a_route_is_refused_to_a_running_process_that_the_ingress_cannot_reach(#[case] chosen: &str) -> Result<(), Failure> {
    let stated = |entry: &str| {
        let place = r#","place":[{"workload":"app:shop/process:web","on":"machine:box"}]"#;
        let shop = r#"{"id":"app:shop","source":{"node":{"path":"shop"}},"processes":{"web":{"port":3000}}}"#.to_owned();
        decode(&backend("", &["box", "web"], &[shop], &format!("{place}{entry}")))
    };
    let entry = r#","ingress":{"machine":"machine:web","addresses":["203.0.113.7"]},"zone":{"cloudflare.zone":{"id":"zone:example.com"}},"routes":[{"target":"app:shop/process:web"}]"#;
    let (closed, open) = (stated("")?, stated(entry)?);
    let machines = observed(closed.environments.first().ok_or(Failure::Missing("environment"))?);
    let before = deployed(&choosing(&closed, "app:shop", machines.clone())??, machines);
    assert_eq!(unreached(choosing(&open, chosen, before)?)?.as_deref(), Some("machine:web"), "{chosen} with the shop on box and the ingress on web");
    Ok(())
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_change_deploys_every_process_of_the_chosen_app_and_of_each_absent_app_it_calls(#[strategy = releases()] release: Release) {
    let (standing, after) = release.applied()?;
    let processes = release.apps(&standing.changing).flat_map(|app| app.processes().map(move |(name, _)| ProcessReference { app: app.id.clone(), process: name.clone() }));
    let processes = processes.map(|process| Address::from(&process)).collect::<BTreeSet<_>>();
    let selected = after.selection.0.keys().filter(|address| matches!(address.kind(), Kind::App | Kind::Process) && is_included(&after, address));
    prop_assert_eq!(selected.cloned().collect::<BTreeSet<_>>(), &standing.changing | &processes, "for {}\n{}", release.chosen, after.selection);
    let placed = hosts(&after);
    prop_assert_eq!(processes.iter().filter(|process| !placed.contains_key(*process)).collect::<Vec<_>>(), Vec::<&Address>::new(), "processes without a machine");
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_change_includes_the_resources_that_are_absent_or_that_no_other_app_holds(#[strategy = releases()] release: Release) {
    let (standing, after) = release.applied()?;
    for held in release.apps(&(&standing.running | &standing.changing)).flat_map(holds) {
        let holders = release.backend.document.apps.iter().filter(|app| holds(app).any(|other| other == held)).map(|app| Address::from(&app.id)).collect::<BTreeSet<_>>();
        let joins = !standing.existing.contains(&held) || holders.is_subset(&standing.changing);
        prop_assert_eq!(is_included(&after, &held), joins, "{} held by {:?}\n{}", held, holders, after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn whatever_a_changing_app_uses_exists_or_is_created_with_it(#[strategy = releases()] release: Release) {
    let (standing, after) = release.applied()?;
    prop_assert_eq!(&after.refused, &BTreeMap::new());
    for app in release.apps(&standing.changing) {
        let is_ready = |address: &Address| is_included(&after, address) || standing.existing.contains(address) && after.selection.role(address) == Some(Role::Required);
        let missing = uses(app, &after)?.into_iter().filter(|address| !is_ready(address)).collect::<Vec<_>>();
        prop_assert_eq!(missing, Vec::new(), "used by {}\n{}", app.id, after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_relay_or_storage_proxy_is_included_exactly_with_a_share_or_instance_it_serves(#[strategy = releases()] release: Release) {
    let (_, after) = release.applied()?;
    for (helper, served) in grouped::<_, _, BTreeSet<_>>(helpers(&after)?.into_iter().map(|(served, helper)| (helper, [served]))) {
        prop_assert_eq!(is_included(&after, &helper), served.iter().any(|address| is_included(&after, address)), "{} serves {:?}\n{}", helper, served, after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_running_app_is_affected_exactly_when_it_uses_something_the_change_or_its_server_includes(#[strategy = releases()] release: Release) {
    let (standing, after) = release.applied()?;
    let shared = after.resources.instances.iter().filter(|instance| instance.shares.iter().any(|share| is_included(&after, &share.owner)));
    let servers = shared.map(Instance::address).collect::<BTreeSet<_>>();
    for app in release.apps(&(&standing.running - &standing.changing)) {
        let is_touched = uses(app, &after)?.iter().any(|used| is_included(&after, used) || servers.contains(used));
        prop_assert_eq!(after.selection.role(&Address::from(&app.id)), is_touched.then_some(Role::Affected), "{}\n{}", app.id, after.selection);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_change_starts_moves_and_stops_nothing_outside_it(#[strategy = releases()] release: Release) {
    let (standing, after) = release.applied()?;
    let [left, before] = [hosts(&after), standing.evidence.running.clone()].map(|mut workloads| {
        workloads.retain(|workload, _| !is_included(&after, workload));
        workloads
    });
    prop_assert_eq!(left, before, "beside {:?}", standing.changing);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_process_changes_alone_while_its_app_runs_and_brings_an_absent_app_whole(#[strategy = releases()] release: Release) {
    let Backend { document, environment } = &release.backend;
    let web = format!("{}/process:web", release.chosen).parse::<Address>()?;
    let included = |chosen: &Address, evidence| {
        let after = changed(document, environment, Change { chosen: Some(nebts![chosen.clone()]), .. }, evidence)?;
        Ok::<_, PlanError>(
            after.selection.0.into_iter().filter(|(address, member)| member.role == Role::Included && address.kind() != Kind::Route).map(|(address, _)| address).collect::<BTreeSet<_>>(),
        )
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
