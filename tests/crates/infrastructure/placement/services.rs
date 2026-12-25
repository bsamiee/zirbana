use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use proptest::prelude::{Just, ProptestConfig, Strategy, prop_assert_eq};
use proptest::property_test;
use rstest::rstest;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::hosting::{HostedService, Replicas, ServiceKind, Workload};
use zirbana::project::Document;
use zirbana::provider::{aws, digitalocean};
use zirbana::reference::Address;
use zirbana::resource::Request;
use zirbana::route::Target;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::Bindings;
use zirbana_placement::services::{DeliveryMode, Hosting};
use zirbana_placement_tests::{Backend, backends, deployed, observed, solved};
use zirbana_project_tests::{assert_refused, decode};

use crate::{Failure, app, backend, planned, production, realized, sending_database};

// --- [VALUES] --------------------------------------------------------------------------

const R2: &str = r#","hosted":[{"cloudflare.objectStorage":{}}]"#;

const DB: &str = r#""db":{"postgres":{}}"#;

const FILES: &str = r#""files":{"bucket":{}}"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Delivery {
    Stored(BTreeMap<String, usize>),
    Forwarded,
}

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

fn deliveries(Backend { document, environment }: &Backend) -> BTreeSet<(String, String, Delivery)> {
    let senders = document.apps.iter().filter(|app| outbox(app).is_none() && app.resources.values().any(|request| matches!(request, Request::Queue(queue) if queue.name.is_some())));
    let senders = senders.map(|app| (format!("{}/queue:mail", app.id), copies(environment, app))).collect::<BTreeMap<_, _>>();
    let delivered = document.apps.iter().flat_map(|app| {
        let delivered = app.resources.iter().flat_map(|(key, request)| {
            let own = format!("{}/{}:{key}", app.id, if matches!(request, Request::Stream(_)) { "stream" } else { "queue" });
            let forwarded = |name: &str| outbox(app).map(|database| (database, name.to_owned(), Delivery::Forwarded));
            match request {
                Request::Stream(_) => vec![Some((own.clone(), own.clone(), Delivery::Stored(BTreeMap::new()))), forwarded(&own)],
                Request::Queue(queue) if queue.name.is_none() => vec![Some((outbox(app).unwrap_or_else(|| own.clone()), own, Delivery::Stored(BTreeMap::new())))],
                Request::Queue(_) => vec![forwarded("queue:mail")],
                Request::Receive(_) => vec![Some((outbox(app).unwrap_or(own), "queue:mail".to_owned(), Delivery::Stored(senders.clone())))],
                _ => Vec::new(),
            }
        });
        delivered.flatten().collect::<Vec<_>>()
    });
    delivered.collect()
}

fn shuffled() -> impl Strategy<Value = (Backend, Backend)> {
    backends().prop_flat_map(|backend| {
        let Backend { document, environment } = backend.clone();
        let lists = (Just(document.apps.clone()).prop_shuffle(), Just(environment.machines.clone()).prop_shuffle(), Just(environment.instances.clone()).prop_shuffle());
        (Just(backend), lists, Just(environment.place.clone()).prop_shuffle(), Just(environment.routes.clone()).prop_shuffle()).prop_map(move |(backend, (apps, machines, instances), place, routes)| {
            let environment = Environment { machines, instances, place, routes, ..environment.clone() };
            (backend, Backend { document: Document { apps, environments: vec![environment.clone()], ..document.clone() }, environment })
        })
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(64))]
fn the_order_of_declarations_changes_nothing(#[strategy = shuffled()] (stated, reordered): (Backend, Backend)) {
    let evidence = observed(&stated.environment);
    let sorted = |Backend { document, environment }: &Backend| {
        solved(document, environment, evidence.clone()).map(|mut placement| {
            placement.processes.sort_by_cached_key(|run| run.process.clone());
            placement.resources.instances.sort_by_cached_key(|instance| instance.name.clone());
            placement.routes.sort_by_cached_key(ToString::to_string);
            placement
        })
    };
    prop_assert_eq!(sorted(&reordered)?, sorted(&stated)?);
}

#[property_test]
fn messages_stay_with_their_receiver_and_each_copy_that_connects_is_counted(#[strategy = backends()] backend: Backend) {
    let Backend { document, environment } = &backend;
    let instances = solved(document, environment, observed(environment))?.resources.instances;
    let shares = instances.iter().flat_map(|instance| &instance.shares);
    let got = shares.clone().flat_map(|share| {
        share.kind.messages().map(|message| {
            let delivery = match &message.delivery {
                DeliveryMode::Stored { senders, .. } => Delivery::Stored(senders.iter().map(|(sender, copies)| (sender.to_string(), *copies)).collect()),
                DeliveryMode::Forwarded(_) => Delivery::Forwarded,
            };
            (share.owner.to_string(), message.name.to_string(), delivery)
        })
    });
    let want = deliveries(&backend);
    prop_assert_eq!(&got.collect::<BTreeSet<_>>(), &want, "homes and outboxes");

    let home = |name: &str| want.iter().find(|(_, held, delivery)| held == name && matches!(delivery, Delivery::Stored(_))).map(|(home, ..)| home.clone());
    let relayed = want.iter().filter(|(.., delivery)| *delivery == Delivery::Forwarded).filter_map(|(outbox, name, _)| Some([outbox.clone(), home(name)?])).collect::<BTreeSet<_>>();
    let mut transfers = BTreeMap::<_, usize>::new();
    relayed.into_iter().flatten().for_each(|end| *transfers.entry(end).or_default() += 1);
    prop_assert_eq!(Bindings::new(&instances).transfer_counts().into_iter().map(|(owner, count)| (owner.to_string(), count)).collect::<BTreeMap<_, _>>(), transfers, "relays at each database");

    for share in shares {
        let users = document.apps.iter().filter(|app| Address::from(&app.id).contains(&share.owner) || app.resources.iter().any(|(key, request)| request.address(&app.id, key) == share.owner));
        prop_assert_eq!(share.replicas, users.map(|app| copies(environment, app)).sum::<usize>(), "copies at {}", share.owner);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn each_machine_that_stores_buckets_runs_one_proxy_and_no_other_does(#[strategy = backends()] backend: Backend) {
    let instances = solved(&backend.document, &backend.environment, observed(&backend.environment))?.resources.instances;
    let on = |category| instances.iter().filter(move |instance| instance.category == category).filter_map(|instance| instance.placed.machine());
    let storing = on(ServiceKind::ObjectStorage).collect::<BTreeSet<_>>();
    prop_assert_eq!(on(ServiceKind::ReverseProxy).sorted().collect::<Vec<_>>(), storing.into_iter().collect::<Vec<_>>());
}

#[rstest]
#[case::supplier_of_the_backend(backend(R2, &["web"], &[app("shop", FILES)], ""), || Ok(Hosting::Provider(HostedService::CloudflareR2 {})))]
#[case::machine_its_row_names_over_a_supplier(
    backend(R2, &["web"], &[app("shop", FILES)], r#","place":[{"workload":"bucket","on":"machine:web"}]"#),
    || Ok(Hosting::Machine { engine: ServiceEngine::Seaweedfs, on: "machine:web".parse()? })
)]
#[case::supplier_of_the_environment_over_the_backends(
    backend(r#","hosted":[{"digitalocean.postgres":{"region":"fra1","size":"db-s-1vcpu-1gb"}}]"#, &["web"], &[app("shop", DB)], r#","hosted":[{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}]"#),
    || Ok(Hosting::Provider(HostedService::AwsRds(aws::Rds { region: "eu-west-1".to_owned(), class: "db.t4g.medium".to_owned(), credential: None })))
)]
#[case::supplier_of_the_instance_over_the_environments(
    production(&[app("shop", DB)], r#","hosted":[{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}],
        "instances":[{"service":"postgres","id":"instance:main","hosted":{"digitalocean.postgres":{"region":"fra1","size":"db-s-1vcpu-1gb"}}}]"#),
    || Ok(Hosting::Provider(HostedService::DigitaloceanPostgres(digitalocean::Postgres { region: "fra1".to_owned(), size: "db-s-1vcpu-1gb".to_owned(), credential: None })))
)]
#[case::selected_engine(production(&[app("shop", r#""sessions":{"kv":{}}"#)], r#","selfHosted":["redis"]"#), || Ok(Hosting::Machine { engine: ServiceEngine::Redis, on: "machine:web".parse()? }))]
fn the_nearest_statement_chooses_who_serves_a_request(#[case] text: String, #[case] want: fn() -> Result<Hosting, Failure>) -> Result<(), Failure> {
    let instances = realized(&text)?.resources.instances;
    assert_eq!(instances.iter().filter(|instance| !instance.shares.is_empty()).map(|instance| &instance.placed.hosting).collect::<Vec<_>>(), [&want()?], "{text}");
    Ok(())
}

#[rstest]
#[case::a_major_version_the_catalog_lacks(production(&[], r#","instances":[{"service":"postgres","id":"instance:main","major":20}]"#), &["`instance:main` major"])]
#[case::an_engine_no_machine_can_run(production(&[app("shop", FILES)], r#","selfHosted":["rustfs"]"#), &["`app:shop/bucket:files`"])]
#[case::an_engine_whose_category_a_supplier_serves(backend(R2, &["web"], &[app("shop", FILES)], r#","selfHosted":["rustfs"]"#), &["`environment:production` selfHosted[0]"])]
#[case::copies_at_a_supplier(production(&[app("shop", DB)], r#","hosted":[{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}],"place":[{"workload":"postgres","replicas":2}]"#), &["`environment:production` place[0].replicas"])]
#[case::workloads_without_a_machine(backend("", &[], &[app("shop", DB)], ""), &["`environment:production` machines", "`environment:production` machines"])]
#[case::every_fault_of_one_environment(
    production(&[app("shop", &format!(r#""{}":{{"postgres":{{}}}}"#, "d".repeat(53)))], r#","scheduling":"cluster","daemons":[{"id":"daemon:sync","command":["sync"],"keep":{"start":"login"}}]"#),
    &["`environment:production` scheduling", &format!("`app:shop/database:{}`", "d".repeat(53)), "`daemon:sync` keep.start"]
)]
fn a_choice_nothing_can_honor_is_refused_where_it_is_stated(#[case] text: String, #[case] want: &[&str]) -> Result<(), Failure> {
    assert_refused(planned(&text)?, want, &text);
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
    let surroundings = r#","zone":{"cloudflare.zone":{"id":"zone:example.com"}},"containers":[{"id":"container:search","image":"busybox:1.37.0","port":8080}]"#;
    let routes = realized(&production(&[shop], &format!("{surroundings}{fields}")))?.routes;
    let got = routes.iter().filter_map(|routed| if let Target::Declared(target) = &routed.route.target { Some((routed.address.fqdn.to_string(), target.to_string())) } else { None });
    assert_eq!(got.sorted().collect::<Vec<_>>(), want.iter().map(|(host, target)| ((*host).to_owned(), (*target).to_owned())).collect::<Vec<_>>(), "{processes}{fields}");
    Ok(())
}

#[rstest]
#[case::alone(DB, "", &[32])]
#[case::beside_a_large_app(DB, r#""memory":"28GiB""#, &[4])]
#[case::two_servers_beside_a_large_app(r#""db":{"postgres":{}},"ledger":{"postgres":{}}"#, r#""memory":"28GiB""#, &[2, 2])]
fn a_database_server_takes_what_its_machine_has_left(#[case] resources: &str, #[case] process: &str, #[case] want: &[u64]) -> Result<(), Failure> {
    let stated = format!(r#"{{"id":"app:shop","source":{{"node":{{"path":"shop"}}}},"resources":{{{resources}}},"processes":{{"web":{{{process}}}}}}}"#);
    let document = decode(&production(&[stated], ""))?;
    let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
    let mut evidence = observed(environment);
    evidence.machines.values_mut().for_each(|limits| limits.memory_bytes = Some(32 << 30));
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
        Err(refused) => {
            let (text, server) = (refused.to_string(), earlier.resources.instances.first().ok_or(Failure::Missing("server"))?.address());
            let shares = ["app:shop/process:web 900.0 MiB".to_owned(), format!("{server} 512.0 MiB")];
            assert!(!fits && shares.iter().all(|share| text.contains(share)), "{text}");
        }
    }
    Ok(())
}
