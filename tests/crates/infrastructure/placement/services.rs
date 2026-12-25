use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use proptest::prelude::{ProptestConfig, prop_assert_eq};
use proptest::property_test;
use rstest::rstest;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::hosting::{HostedService, Replicas, ResourceKind, ServiceKind, Workload};
use zirbana::project::Document;
use zirbana::provider::{aws, digitalocean};
use zirbana::reference::{Address, Kind};
use zirbana::resource::Request;
use zirbana::resource::queue::Role;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::services::{DeliveryMode, Hosting, Instance};
use zirbana_placement_tests::{Backend, backends, deployed, observed, solved};
use zirbana_project_tests::{assert_refused, decode};

use crate::{Failure, app, backend, planned, production, realized, sending_database};

// --- [VALUES] --------------------------------------------------------------------------

const R2: &str = r#","hosted":[{"cloudflare.objectStorage":{}}]"#;

const DB: &str = r#""db":{"postgres":{}}"#;

const FILES: &str = r#""files":{"bucket":{}}"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn copies(environment: &Environment, app: &App) -> usize {
    let continuous = app.processes().filter(|(_, process)| !process.run.is_task()).map(|(name, _)| {
        let workload = Workload::Declared(format!("{}/process:{name}", app.id).parse::<Address>().ok()?);
        let stated = environment.place.iter().find(|row| row.workload == workload).map(|row| row.replicas);
        Some(if let Some(Replicas::Count(count)) = stated { NonZero::<usize>::from(count).get() } else { 1 })
    });
    continuous.flatten().sum::<usize>() + usize::from(app.processes().any(|(_, process)| process.run.is_task()))
}

fn outbox(app: &App) -> Option<String> { sending_database(app).map(|key| format!("{}/database:{key}", app.id)) }

fn deliveries(Backend { document, environment }: &Backend) -> BTreeSet<(String, String, Option<BTreeMap<String, usize>>)> {
    let sends = |app: &&App| app.resources.values().any(|request| request.queue_role() == Some(Role::Sender));
    let senders = document.apps.iter().filter(sends).filter(|app| outbox(app).is_none()).map(|app| (format!("{}/queue:mail", app.id), copies(environment, app))).collect::<BTreeMap<_, _>>();
    let delivered = document.apps.iter().flat_map(|app| app.resources.iter().map(move |(key, request)| (app, key, request))).flat_map(|(app, key, request)| {
        let (message, database) = (request.address(&app.id, key).to_string(), outbox(app));
        let forwarded = database.clone().map(|database| (database, message.clone(), None));
        let stored = |home: String, posting| Some((home, message.clone(), Some(posting)));
        match request {
            Request::Stream(_) => [stored(message.clone(), BTreeMap::new()), forwarded],
            Request::Queue(queue) if queue.name.is_some() => [None, forwarded],
            Request::Queue(_) => [stored(database.unwrap_or_else(|| message.clone()), BTreeMap::new()), None],
            Request::Receive(_) => [stored(database.unwrap_or_else(|| format!("{}/queue:{key}", app.id)), senders.clone()), None],
            _ => [None, None],
        }
    });
    delivered.flatten().collect()
}

fn reversed(Backend { document, environment }: &Backend) -> Backend {
    let mut environment = environment.clone();
    environment.machines.reverse();
    environment.instances.reverse();
    environment.place.reverse();
    environment.routes.reverse();
    Backend { document: Document { apps: document.apps.iter().rev().cloned().collect(), environments: vec![environment.clone()], ..document.clone() }, environment }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(64))]
fn the_order_of_declarations_changes_nothing(#[strategy = backends()] stated: Backend) {
    let sorted = |Backend { document, environment }: &Backend| {
        solved(document, environment, observed(&stated.environment)).map(|mut placement| {
            placement.processes.sort_by_cached_key(|run| run.process.clone());
            placement.resources.instances.sort_by_cached_key(|instance| instance.name.clone());
            placement.routes.sort_by_cached_key(ToString::to_string);
            placement
        })
    };
    prop_assert_eq!(sorted(&reversed(&stated))?, sorted(&stated)?);
}

#[property_test]
fn a_message_is_stored_with_its_receiver_and_forwarded_from_the_database_of_its_sender(#[strategy = backends()] backend: Backend) {
    let instances = solved(&backend.document, &backend.environment, observed(&backend.environment))?.resources.instances;
    let messages = instances.iter().flat_map(|instance| &instance.shares).flat_map(|share| share.kind.messages().map(move |message| (&share.owner, message)));
    let got = messages.map(|(database, message)| {
        let senders = match &message.delivery {
            DeliveryMode::Stored { senders, .. } => Some(senders.iter().map(|(sender, copies)| (sender.to_string(), *copies)).collect::<BTreeMap<_, _>>()),
            DeliveryMode::Forwarded(_) => None,
        };
        (database.to_string(), message.name.to_string(), senders)
    });
    prop_assert_eq!(got.collect::<BTreeSet<_>>(), deliveries(&backend), "messages at each database, with their senders where they are stored");
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_resource_counts_each_copy_of_the_apps_that_connect_to_it(#[strategy = backends()] backend: Backend) {
    let Backend { document, environment } = &backend;
    for share in solved(document, environment, observed(environment))?.resources.instances.iter().flat_map(|instance| &instance.shares) {
        let requests = |app: &App| app.resources.iter().any(|(key, request)| request.address(&app.id, key) == share.owner);
        let users = document.apps.iter().filter(|app| Address::from(&app.id).contains(&share.owner) || requests(app));
        prop_assert_eq!(share.replicas, users.map(|app| copies(environment, app)).sum::<usize>(), "copies at {}", share.owner);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn each_machine_that_stores_buckets_runs_one_proxy_and_no_other_does(#[strategy = backends()] backend: Backend) {
    let instances = solved(&backend.document, &backend.environment, observed(&backend.environment))?.resources.instances;
    let on = |category| instances.iter().filter(move |instance| instance.category == category).filter_map(|instance| instance.placed.machine());
    let storing = on(ServiceKind::Resource(ResourceKind::Bucket)).collect::<BTreeSet<_>>();
    prop_assert_eq!(on(ServiceKind::ReverseProxy).sorted().collect::<Vec<_>>(), storing.into_iter().collect::<Vec<_>>());
}

#[rstest]
#[case::supplier_of_the_backend(backend(R2, &["web"], &[app("shop", FILES)], ""), || Ok((Hosting::Provider(HostedService::CloudflareR2 {}), None)))]
#[case::machine_its_row_names_over_a_supplier(
    backend(R2, &["web"], &[app("shop", FILES)], r#","place":[{"workload":"bucket","on":"machine:web"}]"#),
    || Ok((Hosting::Machine { engine: ServiceEngine::Seaweedfs, on: "machine:web".parse()? }, None))
)]
#[case::supplier_of_the_environment_over_the_backends(
    backend(r#","hosted":[{"digitalocean.postgres":{"region":"fra1","size":"db-s-1vcpu-1gb"}}]"#, &["web"], &[app("shop", DB)],
        r#","hosted":[{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}]"#),
    || Ok((Hosting::Provider(HostedService::AwsRds(aws::Rds { region: "eu-west-1".parse()?, class: "db.t4g.medium".parse()?, .. })), None))
)]
#[case::supplier_and_major_version_of_the_instance_over_the_environments(
    production(&[app("shop", DB)], r#","hosted":[{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}],
        "instances":[{"service":"postgres","id":"instance:main","major":18,"hosted":{"digitalocean.postgres":{"region":"fra1","size":"db-s-1vcpu-1gb"}}}]"#),
    || Ok((Hosting::Provider(HostedService::DigitaloceanPostgres(digitalocean::Postgres { region: "fra1".parse()?, size: "db-s-1vcpu-1gb".parse()?, .. })), Some(18)))
)]
#[case::machine_of_the_instance_over_the_one_of_its_category(
    backend("", &["box", "web"], &[app("shop", DB)], r#","instances":[{"service":"postgres","id":"instance:main"}],
        "place":[{"workload":"app:shop/process:web","on":"machine:web"},{"workload":"postgres","on":"machine:box"},{"workload":"instance:main","on":"machine:web"}]"#),
    || Ok((Hosting::Machine { engine: ServiceEngine::Postgres, on: "machine:web".parse()? }, None))
)]
#[case::selected_object_storage(production(&[app("shop", FILES)], r#","selfHosted":["rustfs"]"#), || Ok((Hosting::Machine { engine: ServiceEngine::Rustfs, on: "machine:web".parse()? }, None)))]
#[case::selected_engine(production(&[app("shop", r#""login":{"kv":{}}"#)], r#","selfHosted":["redis"]"#), || Ok((Hosting::Machine { engine: ServiceEngine::Redis, on: "machine:web".parse()? }, None)))]
fn the_nearest_statement_chooses_who_serves_a_request(#[case] text: String, #[case] want: fn() -> Result<(Hosting, Option<u16>), Failure>) -> Result<(), Failure> {
    let instances = realized(&text)?.resources.instances;
    let serving = instances.into_iter().filter(|instance| !instance.shares.is_empty()).map(|Instance { placed, .. }| (placed.hosting, placed.major.map(NonZero::get)));
    assert_eq!(serving.collect::<Vec<_>>(), [want()?], "{text}");
    Ok(())
}

#[rstest]
#[case::a_major_version_the_catalog_lacks(production(&[], r#","instances":[{"service":"postgres","id":"instance:main","major":20}]"#), &["`instance:main` major"])]
#[case::an_engine_whose_category_a_supplier_serves(backend(R2, &["web"], &[app("shop", FILES)], r#","selfHosted":["rustfs"]"#), &["`environment:production` selfHosted[0]"])]
#[case::workloads_without_a_machine(backend("", &[], &[app("shop", DB)], ""), &["`environment:production` machines", "`environment:production` machines"])]
#[case::every_fault_of_one_environment(
    production(&[], r#","instances":[{"service":"postgres","id":"instance:main","major":20}],"daemons":[{"id":"daemon:sync","command":["sync"],"logs":{"maxFiles":1}}]"#),
    &["`daemon:sync` logs", "`instance:main` major"]
)]
fn a_choice_nothing_can_honor_is_refused_where_it_is_stated(#[case] text: String, #[case] want: &[&str]) -> Result<(), Failure> {
    assert_refused(planned(&text)?, want, &text);
    Ok(())
}

#[rstest]
#[case::identity_provider(production(&[app("desk", r#""login":{"identity":{}}"#)], ""), ServiceEngine::Zitadel)]
fn a_server_no_machine_can_run_gets_neither_a_machine_nor_a_proxy(#[case] text: String, #[case] engine: ServiceEngine) -> Result<(), Failure> {
    let placement = realized(&text)?;
    let servers = placement.resources.instances.iter().map(|instance| &instance.placed.hosting).collect::<Vec<_>>();
    let placed = placement.choices.keys().map(Address::kind).collect::<Vec<_>>();
    assert_eq!((servers, placed), (vec![&Hosting::Unserved(engine)], vec![Kind::Process]), "{text}");
    Ok(())
}

#[rstest]
#[case::the_only_process_that_listens(r#"{"web":{"port":3000},"work":{}}"#, "", &[("example.com", "app:shop/process:web")])]
#[case::none_of_two_that_listen(
    r#"{"web":{"port":3000},"admin":{"port":4000}}"#, r#","routes":[{"target":"container:search","subdomain":"search"}]"#, &[("search.example.com", "container:search")]
)]
#[case::where_its_own_route_leads(r#"{"web":{"port":3000}}"#, r#","routes":[{"target":"app:shop/process:web","subdomain":"www"}]"#, &[("www.example.com", "app:shop/process:web")])]
#[case::beside_a_route_at_another_host(
    r#"{"web":{"port":3000}}"#, r#","routes":[{"target":"container:search","subdomain":"search"}]"#, &[("example.com", "app:shop/process:web"), ("search.example.com", "container:search")]
)]
#[case::replaced_by_a_route_at_its_host(r#"{"web":{"port":3000}}"#, r#","routes":[{"target":"container:search","path":"/api"}]"#, &[("example.com", "container:search")])]
#[case::under_the_label_of_its_environment(r#"{"web":{"port":3000}}"#, r#","label":"live""#, &[("live.example.com", "app:shop/process:web")])]
fn an_app_answers_at_its_zone_until_a_route_takes_the_host(#[case] processes: &str, #[case] fields: &str, #[case] want: &[(&str, &str)]) -> Result<(), Failure> {
    let shop = format!(r#"{{"id":"app:shop","source":{{"node":{{"path":"shop"}}}},"processes":{processes}}}"#);
    let surroundings = r#","zone":{"cloudflare.zone":{"id":"zone:example.com"}},"containers":[{"id":"container:search","image":"busybox:1.37.0","port":8080}],"ingress":{"machine":"machine:web",
        "addresses":["203.0.113.7"]}"#;
    let routes = realized(&production(&[shop], &format!("{surroundings}{fields}")))?.routes;
    let got = routes.iter().filter_map(|routed| Some((routed.address.fqdn.to_string(), routed.route.target.declared()?.to_string())));
    assert_eq!(got.sorted().collect::<Vec<_>>(), want.iter().map(|(host, target)| ((*host).to_owned(), (*target).to_owned())).collect::<Vec<_>>(), "{processes}{fields}");
    Ok(())
}

#[rstest]
#[case::alone(DB, "", None, &[32])]
#[case::beside_a_large_app(DB, r#""memory":"28GiB""#, None, &[4])]
#[case::two_servers_beside_a_large_app(r#""db":{"postgres":{}},"ledger":{"postgres":{}}"#, r#""memory":"28GiB""#, None, &[2, 2])]
#[case::beside_a_store_whose_app_left_the_definition(DB, r#""memory":"28GiB""#, Some((ResourceKind::Kv, ServiceEngine::Valkey, true)), &[3])]
#[case::beside_a_database_whose_app_left_the_definition(DB, r#""memory":"28GiB""#, Some((ResourceKind::Postgres, ServiceEngine::Postgres, true)), &[3])]
#[case::beside_a_volume_whose_server_was_removed(DB, r#""memory":"28GiB""#, Some((ResourceKind::Postgres, ServiceEngine::Postgres, false)), &[4])]
fn a_database_server_takes_what_its_machine_has_left(
    #[case] resources: &str,
    #[case] process: &str,
    #[case] left: Option<(ResourceKind, ServiceEngine, bool)>,
    #[case] want: &[u64],
) -> Result<(), Failure> {
    let stated = format!(r#"{{"id":"app:shop","source":{{"node":{{"path":"shop"}}}},"resources":{{{resources}}},"processes":{{"web":{{{process}}}}}}}"#);
    let document = decode(&production(&[stated], ""))?;
    let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
    let mut evidence = observed(environment);
    evidence.machines.values_mut().for_each(|limits| limits.memory_bytes = Some(32 << 30));
    if let Some((kind, engine, runs)) = left {
        let server = "instance:blog".parse::<Address>()?;
        evidence.retained.extend(evidence.machines.keys().map(|machine| (server.clone(), machine.clone())));
        evidence.running.extend(runs.then(|| (server.clone(), evidence.machines.keys().map(|machine| (machine.clone(), 1)).collect())));
        evidence.servers.insert(server, (kind.into(), engine));
    }
    let placement = solved(&document, environment, evidence)?;
    let capacity = Some("32GiB".parse()?);
    let got = placement.resources.instances.iter().filter_map(|instance| Some(placement.service_memory(&instance.address(), capacity)?.0.get() >> 30)).collect::<Vec<_>>();
    assert_eq!(got, want, "{resources} beside {process}");
    Ok(())
}

#[rstest]
#[case::new_beside_a_new_app(false, 900, false)]
#[case::new_beside_a_new_app_that_leaves_enough(false, 512, true)]
#[case::running_beside_a_running_app(true, 900, true)]
fn a_database_server_is_refused_only_where_it_is_new(#[case] runs: bool, #[case] mebibytes: u64, #[case] fits: bool) -> Result<(), Failure> {
    let stated = format!(r#"{{"id":"app:shop","source":{{"node":{{"path":"shop"}}}},"resources":{{{DB}}},"processes":{{"web":{{"memory":"{mebibytes}MiB"}}}}}}"#);
    let document = decode(&production(&[stated], ""))?;
    let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
    let mut evidence = observed(environment);
    let earlier = solved(&document, environment, evidence.clone())?;
    evidence.machines.values_mut().for_each(|limits| limits.memory_bytes = Some(1 << 30));
    let evidence = if runs { deployed(&earlier, evidence) } else { evidence };
    match solved(&document, environment, evidence) {
        Ok(placement) => {
            let server = placement.resources.instances.first().ok_or(Failure::Missing("server"))?.address();
            assert_eq!((fits, placement.service_memory(&server, Some("1GiB".parse()?))), (true, Some("512MiB".parse()?)));
        }
        Err(PlanError::Conflicts(conflicts)) => {
            let server = earlier.resources.instances.first().ok_or(Failure::Missing("server"))?.address();
            let want = BTreeMap::from([("app:shop/process:web".parse()?, u128::from(mebibytes) << 20), (server, 512 << 20)]);
            assert!(!fits && conflicts.iter().any(|conflict| matches!(conflict, PlacementConflict::Capacity { needed, .. } if *needed == want)), "{conflicts:?}");
        }
        Err(refused) => return Err(refused.into()),
    }
    Ok(())
}
