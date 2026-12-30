use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use proptest::prelude::{ProptestConfig, prop_assert_eq};
use proptest::property_test;
use rstest::rstest;
use zirbana::hosting::{HostedService, Replicas, ResourceKind, ServiceKind, Workload};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::{aws, digitalocean};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{app::App, environment::Environment};
use zirbana::{resource::Request, resource::queue::Role};
use zirbana_placement::inventory::FailureDomain;
use zirbana_placement::services::Hosting;
use zirbana_placement::{PlacementConflict, PlanError, catalog::ServiceEngine};
use zirbana_placement_tests::{Backend, backends, deployed, observed, solved};
use zirbana_project_tests::{assert_refused, decode};

use crate::{DB, Failure, app, backend, planned, production, realized, sending_database, target, web_app};

// --- [VALUES] --------------------------------------------------------------------------

const R2: &str = r#","hosted":[{"cloudflare.objectStorage":{}}]"#;

const FILES: &str = r#""files":{"bucket":{}}"#;

// --- [FIXTURES] ------------------------------------------------------------------------

fn copies(environment: &Environment, app: &App) -> usize {
    let continuous = app.processes().filter(|(_, process)| !process.run.is_task()).map(|(name, _)| {
        let workload = Workload::Declared(Address::from(&app.id).child(Segment::Process(name.clone())));
        match environment.place.iter().find(|row| row.workload == workload).map(|row| &row.replicas) {
            Some(Replicas::Count(count)) => NonZero::<usize>::from(*count).get(),
            Some(Replicas::Autoscale(range)) => NonZero::<usize>::from(range.max()).get(),
            Some(Replicas::Each) | None => 1,
        }
    });
    continuous.sum::<usize>() + usize::from(app.processes().any(|(_, process)| process.run.is_task()))
}

pub(super) fn deliveries(Backend { document, environment }: &Backend) -> BTreeSet<(Address, Address, Option<BTreeMap<Address, usize>>)> {
    let senders = document.apps.iter().filter(|app| sending_database(app).is_none()).flat_map(|app| {
        let queues = app.resources.iter().filter(|(_, request)| request.queue_role() == Some(Role::Sender));
        queues.map(move |(key, request)| (request.address(&app.id, key), (Address::from(&app.id).child(Segment::Queue(key.into())), copies(environment, app))))
    });
    let senders = senders.into_grouping_map().collect::<BTreeMap<_, _>>();
    let delivered = document.apps.iter().flat_map(|app| app.resources.iter().map(move |(key, request)| (app, key, request))).flat_map(|(app, key, request)| {
        let (message, database) = (request.address(&app.id, key), sending_database(app));
        let forwarded = database.clone().map(|database| (database, message.clone(), None));
        let stored = |home, posting| Some((home, message.clone(), Some(posting)));
        match request {
            Request::Stream(_) => [stored(message.clone(), BTreeMap::new()), forwarded],
            Request::Queue(queue) if queue.name.is_some() => [None, forwarded],
            Request::Queue(_) => [stored(database.unwrap_or_else(|| message.clone()), BTreeMap::new()), None],
            Request::Receive(_) => [stored(database.unwrap_or_else(|| Address::from(&app.id).child(Segment::Queue(key.into()))), senders.get(&message).cloned().unwrap_or_default()), None],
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

// --- [RESOLUTION]

#[property_test(config = ProptestConfig::with_cases(64))]
fn declaration_order_preserves_placement(#[strategy = backends()] stated: Backend) {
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
fn receivers_store_messages_and_sender_databases_forward_them(#[strategy = backends()] backend: Backend) {
    let instances = solved(&backend.document, &backend.environment, observed(&backend.environment))?.resources.instances;
    let messages = instances.iter().flat_map(|instance| &instance.shares).flat_map(|share| share.kind.messages().map(move |message| (&share.owner, message)));
    let got = messages.map(|(database, message)| {
        let senders = message.delivery.is_stored().then(|| message.delivery.senders().map(|(owner, sender)| (owner.clone(), sender.replicas)).collect::<BTreeMap<_, _>>());
        (database.clone(), message.name.clone(), senders)
    });
    prop_assert_eq!(got.collect::<BTreeSet<_>>(), deliveries(&backend), "messages at each database, with their senders where they are stored");
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn resource_demand_counts_every_app_replica(#[strategy = backends()] backend: Backend) {
    let Backend { document, environment } = &backend;
    for share in solved(document, environment, observed(environment))?.resources.instances.iter().flat_map(|instance| &instance.shares) {
        let requests = |app: &App| app.resources.iter().any(|(key, request)| request.address(&app.id, key) == share.owner);
        let users = document.apps.iter().filter(|app| Address::from(&app.id).contains(&share.owner) || requests(app));
        prop_assert_eq!(share.replicas, users.map(|app| copies(environment, app)).sum::<usize>(), "copies at {}", share.owner);
    }
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn hosts_of_buckets_and_of_possible_callers_run_one_proxy_each(#[strategy = backends()] backend: Backend) {
    let Backend { document, environment } = &backend;
    let instances = solved(document, environment, observed(environment))?.resources.instances;
    let on = |category| instances.iter().filter(move |instance| instance.category == category).flat_map(|instance| instance.hosting.machines());
    let calls = document.apps.iter().any(|app| app.resources.values().any(|request| matches!(request, Request::Process(_))));
    let calling = environment.machines.iter().map(|machine| &machine.id).filter(|_| calls && environment.machines.len() > 1);
    let fronted = on(ServiceKind::Resource(ResourceKind::Bucket)).chain(calling).collect::<BTreeSet<_>>();
    prop_assert_eq!(on(ServiceKind::ReverseProxy).sorted().collect::<Vec<_>>(), fronted.into_iter().collect::<Vec<_>>());
}

// --- [HOSTING]

#[rstest]
#[case::supplier_of_the_backend(backend(R2, &["web"], &[app("shop", FILES)], ""), || Ok(Hosting::Provider { offering: HostedService::CloudflareR2 {}, major: None }))]
#[case::machine_its_row_names_over_a_supplier(
    backend(R2, &["web"], &[app("shop", FILES)], r#","place":[{"workload":"bucket","on":"machine:web"}]"#),
    || Ok(Hosting::Machines { engine: ServiceEngine::Seaweedfs, on: NEBTreeSet::new("machine:web".parse()?) })
)]
#[case::supplier_of_the_environment_over_the_backends(
    backend(r#","hosted":[{"digitalocean.postgres":{"region":"fra1","size":"db-s-1vcpu-1gb"}}]"#, &["web"], &[app("shop", DB)],
        r#","hosted":[{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}]"#),
    || Ok(Hosting::Provider { offering: HostedService::AwsRds(aws::Rds { region: "eu-west-1".parse()?, class: "db.t4g.medium".parse()?, .. }), major: None })
)]
#[case::supplier_and_major_version_of_the_instance_over_the_environments(
    production(&[app("shop", DB)], r#","hosted":[{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}],
        "instances":[{"service":"postgres","id":"instance:main","major":18,"hosted":{"digitalocean.postgres":{"region":"fra1","size":"db-s-1vcpu-1gb"}}}]"#),
    || Ok(Hosting::Provider {
        offering: HostedService::DigitaloceanPostgres(digitalocean::Postgres { region: "fra1".parse()?, size: "db-s-1vcpu-1gb".parse()?, .. }),
        major: NonZero::new(18)
    })
)]
#[case::machine_of_the_instance_over_the_one_of_its_category(
    backend("", &["box", "web"], &[app("shop", DB)], r#","instances":[{"service":"postgres","id":"instance:main"}],
        "place":[{"workload":"app:shop/process:web","on":"machine:web"},{"workload":"postgres","on":"machine:box"},{"workload":"instance:main","on":"machine:web"}]"#),
    || Ok(Hosting::Machines { engine: ServiceEngine::Postgres, on: NEBTreeSet::new("machine:web".parse()?) })
)]
#[case::selected_object_storage(
    production(&[app("shop", FILES)], r#","selfHosted":["rustfs"]"#),
    || Ok(Hosting::Machines { engine: ServiceEngine::Rustfs, on: NEBTreeSet::new("machine:web".parse()?) })
)]
#[case::selected_engine(
    production(&[app("shop", r#""login":{"kv":{}}"#)], r#","selfHosted":["redis"]"#),
    || Ok(Hosting::Machines { engine: ServiceEngine::Redis, on: NEBTreeSet::new("machine:web".parse()?) })
)]
fn most_specific_hosting_rule_selects_provider_and_version(#[case] text: String, #[case] want: fn() -> Result<Hosting, Failure>) -> Result<(), Failure> {
    let instances = realized(&text)?.resources.instances;
    let serving = instances.into_iter().filter(|instance| !instance.shares.is_empty()).map(|instance| instance.hosting);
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
fn unsupported_settings_identify_their_declarations(#[case] text: String, #[case] want: &[&str]) -> Result<(), Failure> {
    assert_refused(planned(&text)?, want, &text);
    Ok(())
}

#[rstest]
#[case::a_default_in_another_spelling(r#","postgres":{"Cron.Database_Name":"other"}"#, "`environment:production` postgres.Cron.Database_Name")]
#[case::an_instance_over_a_fitting_default(
    r#","postgres":{"cron.database_name":"shop_db"},"instances":[{"service":"postgres","id":"instance:main","settings":{"cron.database_name":"other"}}]"#,
    "`instance:main`"
)]
fn refused_parameters_identify_the_declaration_that_states_them(#[case] fields: &str, #[case] want: &str) -> Result<(), Failure> {
    let document = decode(&production(&[app("shop", r#""db":{"postgres":{"extensions":["pg_cron"]}}"#)], fields))?;
    let environment = target(&document)?;
    let conflicts = match solved(&document, environment, observed(environment)) {
        Err(PlanError::Conflicts(conflicts)) => Vec::from(conflicts),
        placement => placement?.refused.into_values().flatten().collect(),
    };
    let refused = conflicts.into_iter().filter_map(|conflict| if let PlacementConflict::Invalid(refusal) = conflict { Some(refusal.at.to_string()) } else { None });
    assert_eq!(refused.collect::<Vec<_>>(), [want], "{fields}");
    Ok(())
}

#[rstest]
#[case::database(r#""it":{"postgres":{}}"#, "database")]
#[case::cache(r#""it":{"cache":{}}"#, "cache")]
#[case::key_value_store(r#""it":{"kv":{}}"#, "kv")]
#[case::bucket(r#""it":{"bucket":{}}"#, "bucket")]
fn what_another_backend_grants_takes_no_server_here(#[case] request: &str, #[case] kind: &str) -> Result<(), Failure> {
    let bound = format!(r#","overrides":[{{"app":"app:shop","resources":{{"it":{{"granted":"other/production/app:web/{kind}:views@67e55044-10b1-426f-9247-bb680e5fe0c8"}}}}}}]"#);
    let text = production(&[app("shop", request)], &bound);
    let placement = realized(&text)?;
    assert_eq!(placement.resources.instances.iter().map(|instance| instance.category).collect::<Vec<_>>(), Vec::<ServiceKind>::new(), "{text}");
    Ok(())
}

#[test]
fn unserved_identity_provider_has_no_machine_or_proxy() -> Result<(), Failure> {
    let text = production(&[app("desk", r#""login":{"identity":{}}"#)], "");
    let placement = realized(&text)?;
    let servers = placement.resources.instances.iter().map(|instance| &instance.hosting).collect::<Vec<_>>();
    let placed = placement.choices.keys().map(Address::kind).collect::<Vec<_>>();
    assert_eq!((servers, placed), (vec![&Hosting::Unserved(ServiceEngine::Zitadel)], vec![Kind::Process]), "{text}");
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
fn explicit_routes_override_default_app_hosts(#[case] processes: &str, #[case] fields: &str, #[case] want: &[(&str, &str)]) -> Result<(), Failure> {
    let shop = format!(r#"{{"id":"app:shop","source":{{"node":{{"path":"shop"}}}},"processes":{processes}}}"#);
    let surroundings = r#","zone":{"cloudflare.zone":{"id":"zone:example.com"}},"containers":[{"id":"container:search","image":"busybox:1.37.0","port":8080}],"ingress":{"entrances":"machine:web"}"#;
    let routes = realized(&production(&[shop], &format!("{surroundings}{fields}")))?.routes;
    let got = routes.iter().filter_map(|routed| Some((routed.hostname.to_string(), routed.route.target.declared()?.to_string())));
    assert_eq!(got.sorted().collect::<Vec<_>>(), want.iter().map(|(host, target)| ((*host).to_owned(), (*target).to_owned())).collect::<Vec<_>>(), "{processes}{fields}");
    Ok(())
}

// --- [MEMORY]

#[rstest]
#[case::alone(DB, "", None, &[32])]
#[case::beside_a_large_app(DB, r#""memory":"28GiB""#, None, &[4])]
#[case::two_servers_beside_a_large_app(r#""db":{"postgres":{}},"ledger":{"postgres":{}}"#, r#""memory":"28GiB""#, None, &[2, 2])]
#[case::beside_a_store_whose_app_left_the_definition(DB, r#""memory":"28GiB""#, Some((ResourceKind::Kv, ServiceEngine::Valkey, true)), &[3])]
#[case::beside_a_database_whose_app_left_the_definition(DB, r#""memory":"28GiB""#, Some((ResourceKind::Postgres, ServiceEngine::Postgres, true)), &[3])]
#[case::beside_a_volume_whose_server_was_removed(DB, r#""memory":"28GiB""#, Some((ResourceKind::Postgres, ServiceEngine::Postgres, false)), &[4])]
fn database_servers_share_remaining_memory(#[case] resources: &str, #[case] process: &str, #[case] left: Option<(ResourceKind, ServiceEngine, bool)>, #[case] want: &[u64]) -> Result<(), Failure> {
    let stated = web_app("shop", resources, &format!("{{{process}}}"));
    let document = decode(&production(&[stated], ""))?;
    let environment = target(&document)?;
    let mut evidence = observed(environment);
    evidence.machines.values_mut().for_each(|limits| limits.memory_bytes = Some(32 << 30));
    if let Some((kind, engine, runs)) = left {
        let server = "instance:blog".parse::<Address>()?;
        evidence.retained.insert(server.clone(), evidence.machines.keys().cloned().collect());
        evidence.running.extend(runs.then(|| (server.clone(), evidence.machines.keys().map(|machine| (machine.clone(), 1)).collect())));
        evidence.servers.insert(server, (kind.into(), engine));
    }
    let budgets = solved(&document, environment, evidence)?.memory;
    let got = budgets.values().flat_map(BTreeMap::values).map(|budget| budget.0.get() >> 30).collect::<Vec<_>>();
    assert_eq!(got, want, "{resources} beside {process}");
    Ok(())
}

#[rstest]
#[case::new_beside_a_new_app(false, 900, false)]
#[case::new_beside_a_new_app_that_leaves_enough(false, 512, true)]
#[case::running_beside_a_running_app(true, 900, true)]
fn minimum_database_memory_applies_to_new_servers(#[case] runs: bool, #[case] mebibytes: u64, #[case] fits: bool) -> Result<(), Failure> {
    let stated = web_app("shop", DB, &format!(r#"{{"memory":"{mebibytes}MiB"}}"#));
    let document = decode(&production(&[stated], ""))?;
    let environment = target(&document)?;
    let mut evidence = observed(environment);
    let earlier = solved(&document, environment, evidence.clone())?;
    evidence.machines.values_mut().for_each(|limits| limits.memory_bytes = Some(1 << 30));
    let evidence = if runs { deployed(&earlier, evidence) } else { evidence };
    match solved(&document, environment, evidence) {
        Ok(placement) => {
            let budgets = placement.memory.values().flat_map(BTreeMap::values).copied().collect::<Vec<_>>();
            assert_eq!((fits, budgets), (true, vec!["512MiB".parse()?]));
        }
        Err(PlanError::Conflicts(conflicts)) => {
            let server = earlier.resources.instances.first().ok_or(Failure::Missing("server"))?.address();
            let want = BTreeMap::from([("app:shop/process:web".parse()?, mebibytes << 20), (server, 512 << 20)]);
            assert!(!fits && conflicts.iter().any(|conflict| matches!(conflict, PlacementConflict::Capacity { needed, .. } if *needed == want)), "{conflicts:?}");
        }
        Err(refused) => return Err(refused.into()),
    }
    Ok(())
}

// --- [FAILURE_DOMAINS]

#[rstest]
#[case::each_in_a_place_of_its_own([Some("a"), Some("b"), Some("c")], 2, &[])]
#[case::two_in_one_place([Some("a"), Some("a"), Some("b")], 1, &[])]
#[case::two_in_one_place_that_both_have_to_answer([Some("a"), Some("a"), Some("b")], 2, &["north", "south"])]
#[case::all_in_one_place([Some("a"), Some("a"), Some("a")], 1, &["north", "south", "west"])]
#[case::one_whose_place_nobody_states([Some("a"), Some("b"), None], 1, &["west"])]
#[case::nothing_waits_for_another([None, None, None], 0, &[])]
fn a_server_is_exposed_where_the_loss_of_its_place_leaves_too_few(#[case] sites: [Option<&str>; 3], #[case] count: usize, #[case] want: &[&str]) -> Result<(), Failure> {
    const MACHINES: [&str; 3] = ["north", "south", "west"];
    let stated = iter::zip(MACHINES, sites).filter_map(|(machine, site)| Some((machine, site?)));
    let domains = stated.map(|(machine, site)| Ok((machine.parse()?, FailureDomain::Site(site.parse()?)))).collect::<Result<BTreeMap<Name, _>, Failure>>()?;
    let on = MACHINES.iter().map(|machine| Id::<{ Kind::Machine }>::parse_name(machine)).collect::<Result<BTreeSet<_>, _>>()?;
    let hosting = Hosting::Machines { engine: ServiceEngine::Postgres, on: NEBTreeSet::try_from_set(on).ok_or(Failure::Missing("machines"))? };
    let exposed = hosting.exposed(count, |machine| domains.get(machine)).into_iter().map(|machine| machine.name().as_ref()).collect::<Vec<&str>>();
    assert_eq!(exposed, want, "{domains:?}");
    Ok(())
}
