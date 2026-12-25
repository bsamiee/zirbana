use core::assert_matches;
use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use rstest::rstest;
use zirbana::errors::InvalidValue;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::names::Name;
use zirbana::provider::{digitalocean, google};
use zirbana::reference::{Address, Id, Kind};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::placement::placed;
use zirbana_placement::scheduling::{Evidence, Limits, Resource};
use zirbana_placement::selection::Change;
use zirbana_placement::services::{Hosting, NativeNames};
use zirbana_placement_tests::{observed, solved};
use zirbana_project_tests::{assert_refused, decode};

use super::{ONE, app, planned, realized};
use crate::Failure;

// --- [VALUES] --------------------------------------------------------------------------

const TWO: &str = r#","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}},{"id":"machine:box","capacity":{"ssh":{"host":"203.0.113.8"}}}]"#;

const CONTAINER: &str = r#","containers":[{"id":"container:search","image":"busybox:1.37.0"}]"#;

const DAEMON: &str = r#","daemons":[{"id":"daemon:sync","command":["sync"]}]"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document(apps: &str, fields: &str) -> String {
    format!(
        r#"{{"schema":"<version>","backend":"studio","hosted":[{{"cloudflare.objectStorage":{{}}}},{{"doppler.project":{{}}}}],"apps":[{apps}],
        "environments":[{{"id":"environment:production"{fields}}}]}}"#
    )
}

fn at(address: &str) -> Result<Address, InvalidValue> { address.parse() }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [LANDING]

#[test]
fn placement_omits_apps_without_a_target() -> Result<(), Failure> {
    let apps = [
        app("portfolio", r#","resources":{"db":{"postgres":{}},"files":{"bucket":{}},"sessions": { "cache": {} }},"processes":{"web":{"port":3000},"work":{}}"#),
        r#"{"id":"app:resize","source":{"node":{"path":"./apps/resize"}},"resources":{"db":{"postgres":{}}},"processes":{"work":{}}}"#.to_owned(),
        r#"{"id":"app:docs","source":{"node":{"path":"./apps/docs"}},"resources":{"sessions": { "kv": {} }},"processes":{"web":{}}}"#.to_owned(),
    ];
    let rows = [
        r#"{"workload":"app:portfolio/process:web","replicas":"each"}"#,
        r#"{"workload":"app:portfolio/process:work","on":"machine:box"}"#,
        r#"{"workload":"app:resize/process:work","on":"machine:web","replicas":2}"#,
        r#"{"workload":"container:search","on":"machine:box"}"#,
        r#"{"workload":"daemon:sync","on":"machine:box"}"#,
        r#"{"workload":"instance:main","on":"machine:box"}"#,
        r#"{"workload":"instance:jobs","on":"machine:web"}"#,
        r#"{"workload":"cache","on":"machine:web"}"#,
    ];
    let instances = r#","instances":[{"service":"postgres","id":"instance:main"},{"service":"postgres","id":"instance:jobs","serves":["app:resize"]}]"#;
    let network = r#","networks":[{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web","machine:box"]}]}]"#;
    let fields = format!(r#"{TWO},"apps":["app:portfolio","app:resize"]{network}{instances}{CONTAINER}{DAEMON},"place":[{}]"#, rows.join(","));
    let definition = decode(&document(&apps.join(","), &fields))?;
    let environment = definition.environments.first().ok_or(Failure::Environment)?;
    let (web, storage) = ("machine:web".parse::<Id<{ Kind::Machine }>>()?, "machine:box".parse::<Id<{ Kind::Machine }>>()?);
    let mut evidence = observed(environment);
    evidence.addresses = BTreeMap::from([(web.name().clone(), BTreeSet::from([Ipv4Addr::new(10, 30, 1, 7).into()])), (storage.name().clone(), BTreeSet::from([Ipv4Addr::new(10, 30, 1, 8).into()]))]);
    let placement = solved(&definition, environment, evidence)?;
    let got = placement.allocations().map(|allocation| (allocation.workload.clone(), allocation.machine.clone(), allocation.copies)).sorted_unstable().collect::<Vec<_>>();
    let want = [
        (at("container:search")?, storage.clone(), 1),
        (at("daemon:sync")?, storage.clone(), 1),
        (at("instance:main")?, storage.clone(), 1),
        (at("instance:jobs")?, web.clone(), 1),
        (at("instance:cache-app-portfolio-sessions")?, web.clone(), 1),
        (at("app:portfolio/process:web")?, web.clone(), 1),
        (at("app:portfolio/process:web")?, storage.clone(), 1),
        (at("app:portfolio/process:work")?, storage.clone(), 1),
        (at("app:resize/process:work")?, web.clone(), 2),
    ];
    assert_eq!(got, want.into_iter().sorted_unstable().collect::<Vec<_>>());
    let hosted = placement
        .resources
        .instances
        .iter()
        .filter_map(|instance| match &instance.placed.hosting {
            Hosting::Provider(offering) => Some((instance.category, offering)),
            Hosting::Machine { .. } => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(hosted, [(ServiceKind::ObjectStorage, &HostedService::CloudflareR2 {})]);
    for (source, destination, address) in [(&web, &storage, Ipv4Addr::new(10, 30, 1, 8)), (&storage, &web, Ipv4Addr::new(10, 30, 1, 7))] {
        let paths = placement
            .paths
            .between(source, destination)
            .iter()
            .map(|path| (path.network.as_ref().map(Name::as_ref), path.source.to_string(), path.destination.to_string(), path.kind.as_ref(), path.observed));
        let subnet = "10.30.1.0/24".to_owned();
        assert_eq!(paths.collect::<Vec<_>>(), [(Some("office"), subnet.clone(), subnet, None, Some(address.into()))], "{source} -> {destination}");
    }
    Ok(())
}

#[rstest]
#[case::implied_process_of_no_machine(&app("portfolio", ""), "", &["`environment:production` machines"])]
#[case::derived_database_of_no_machine_beside_a_bucket_at_its_provider(
    &app("portfolio", r#","resources":{"db":{"postgres":{}},"files":{"bucket":{}}}"#),
    "",
    &["`environment:production` machines", "`environment:production` machines"]
)]
#[case::container_of_no_machine("", CONTAINER, &["`environment:production` machines"])]
#[case::container_everywhere_would_create_two_copies(
    "",
    &format!(r#"{TWO}{CONTAINER},"place":[{{"workload":"container:search","on":["machine:web","machine:box"],"replicas":"each"}}]"#),
    &["`environment:production` place[0].replicas"]
)]
#[case::daemon_everywhere_would_create_two_copies("", &format!(r#"{TWO}{DAEMON},"place":[{{"workload":"daemon:sync","replicas":"each"}}]"#), &["`environment:production` place[0].replicas"])]
#[case::instance_of_two_copies_on_one_machine(
    "",
    &format!(r#"{ONE},"instances":[{{"service":"cache","id":"instance:sessions"}}],"place":[{{"workload":"instance:sessions","on":"machine:web","replicas":2}}]"#),
    &["`environment:production` place[0].replicas"]
)]
fn invalid_declarations_keep_each_workload_and_cause(#[case] apps: &str, #[case] fields: &str, #[case] want: &[&str]) -> Result<(), Failure> {
    assert_refused(planned(&document(apps, fields))?, want, fields);
    Ok(())
}

#[test]
fn one_copy_uses_the_observed_candidate_and_missing_evidence_keeps_both_causes() -> Result<(), Failure> {
    let fields = format!(r#"{TWO}{CONTAINER},"place":[{{"workload":"container:search","on":["machine:box","machine:web"],"replicas":1}}]"#);
    let definition = decode(&document("", &fields))?;
    let environment = definition.environments.first().ok_or(Failure::Environment)?;
    let workload = at("container:search")?;
    let (box_name, web) = (Name::try_new("box")?, Name::try_new("web")?);
    let mut evidence = observed(environment);
    evidence.machines.get_mut(&box_name).ok_or(Failure::Missing("box evidence"))?.available = false;
    let intent = placed(&definition, environment, &NativeNames::default()).map_err(PlanError::Refused)?;
    let initial = intent.schedule(&definition, environment, Change::default(), evidence.clone());
    let unsuitable = |found: &PlacementConflict, name: &Name| matches!(found, PlacementConflict::Unsuitable { workload: refused, machine, .. } if *refused == workload && machine == name);
    let eligible = initial.eligibility(&workload)?.into_iter().map(|(host, bounds)| (host.name().to_string(), bounds)).collect::<BTreeMap<_, _>>();
    assert_matches!((eligible.get("box"), eligible.get("web")), (Some(Err(conflict)), Some(Ok(bounds))) if unsuitable(conflict, &box_name) && *bounds == (0..=1), "{eligible:?}");
    let placement = initial.solve(microlp::SolveOptions::default())?;
    assert_eq!(placement.allocations().map(|entry| (entry.workload.clone(), entry.machine.name(), entry.copies)).collect::<Vec<_>>(), [(workload.clone(), &web, 1)]);

    evidence.machines.remove(&web);
    assert_matches!(placement.admit(&definition, environment, &evidence).1, Err(PlanError::Conflicts(conflicts)) if matches!(conflicts.as_ref().as_slice(), [only] if unsuitable(only, &web)));
    let outcome = intent.schedule(&definition, environment, Change::default(), evidence).solve(microlp::SolveOptions::default());
    assert_matches!(outcome, Err(PlanError::Conflicts(conflicts)) if matches!(
        conflicts.as_ref().as_slice(),
        [first, second, PlacementConflict::Count { copies: 1, assigned: 0, .. }] if unsuitable(first, &box_name) && unsuitable(second, &web)
    ));
    Ok(())
}

#[test]
fn capacity_and_private_paths_are_admitted_again_from_fresh_observations() -> Result<(), Failure> {
    let source = app("portfolio", r#","resources":{"db":{"postgres":{}}},"processes":{"web":{"port":3000,"cpus":2},"work":{"run": "release","gpus":1}}"#);
    let network =
        r#","networks":[{"id":"network:office","blocks":["10.20.0.0/16"],"subnets":[{"cidr":"10.20.1.0/24","machines":["machine:web"]},{"cidr":"10.20.2.0/24","machines":["machine:box"]}]}]"#;
    let rows = r#","place":[{"workload":"app:portfolio/process:web","on":["machine:web","machine:box"],"replicas":3},
        {"workload":"app:portfolio/process:work","on":"machine:box"},{"workload":"postgres","on":"machine:box"}]"#;
    let definition = decode(&document(&source, &format!("{TWO}{network}{rows}")))?;
    let environment = definition.environments.first().ok_or(Failure::Environment)?;
    let (web, storage) = (Name::try_new("web")?, Name::try_new("box")?);
    let available = Limits { available: true, disk_bytes: Some(128 << 30), memory_bytes: Some(1 << 30), ..Limits::default() };
    let machines = [(web.clone(), Limits { cpus: Some(2), ..available.clone() }), (storage.clone(), Limits { cpus: Some(4), gpus: Some(1), ..available })];
    let addresses = [(web.clone(), BTreeSet::from([Ipv4Addr::new(10, 20, 1, 7).into()])), (storage.clone(), BTreeSet::from([Ipv4Addr::new(10, 20, 2, 8).into()]))];
    let mut evidence = Evidence { machines: BTreeMap::from(machines), addresses: BTreeMap::from(addresses), ..Evidence::default() };
    let placement = solved(&definition, environment, evidence.clone())?;

    evidence.addresses.insert(storage.clone(), BTreeSet::from([Ipv4Addr::new(10, 20, 2, 27).into()]));
    placement.admit(&definition, environment, &evidence).1?;

    evidence.machines.get_mut(&web).ok_or(Failure::Missing("web evidence"))?.cpus = Some(1);
    evidence.addresses.insert(storage.clone(), BTreeSet::from([Ipv4Addr::new(192, 0, 2, 8).into()]));
    let changed = placement.admit(&definition, environment, &evidence).1;
    assert_matches!(changed, Err(PlanError::Conflicts(conflicts)) if matches!(
        conflicts.as_ref().as_slice(),
        [
            PlacementConflict::Capacity { machine: short, resource: Resource::Cpu, required: 2, observed: Some(1), .. },
            PlacementConflict::Unreachable { machine: cut, .. }
        ] if *short == web && *cut == web
    ));

    evidence.machines.get_mut(&storage).ok_or(Failure::Missing("box evidence"))?.gpus = None;
    let unobserved = solved(&definition, environment, evidence);
    assert_matches!(unobserved, Err(PlanError::Conflicts(conflicts)) if conflicts.iter().any(|conflict| matches!(
        conflict,
        PlacementConflict::Capacity { machine, resource: Resource::Gpu, required: 1, observed: None, .. } if *machine == storage
    )));
    Ok(())
}

#[rstest]
#[case::alone(r#""db":{"postgres":{}}"#, "", &[32])]
#[case::beside_a_large_app(r#""db":{"postgres":{}}"#, r#","memory":"28GiB""#, &[4])]
#[case::two_servers_beside_a_large_app(r#""db":{"postgres":{}},"ledger":{"postgres":{}}"#, r#","memory":"28GiB""#, &[2, 2])]
fn a_database_server_takes_what_its_machine_has_left(#[case] resources: &str, #[case] memory: &str, #[case] want: &[u64]) -> Result<(), Failure> {
    let source = app("portfolio", &format!(r#","resources":{{{resources}}},"processes":{{"web":{{"port":3000{memory}}}}}"#));
    let definition = decode(&document(&source, ONE))?;
    let environment = definition.environments.first().ok_or(Failure::Environment)?;
    let mut evidence = observed(environment);
    evidence.machines.values_mut().for_each(|limits| limits.memory_bytes = Some(32 << 30));
    let placement = solved(&definition, environment, evidence)?;
    let capacity = Some("32GiB".parse()?);
    let got = placement.resources.instances.iter().filter_map(|instance| Some(placement.service_memory(&instance.address(), capacity)?.0.get() >> 30)).collect::<Vec<_>>();
    assert_eq!(got, want, "{resources} beside an app with {memory:?}");
    Ok(())
}

// --- [HOSTING]

#[rstest]
#[case::bucket_uses_the_backend_provider(r#""files":{"bucket":{}}"#, "", ServiceKind::ObjectStorage, || Ok(Hosting::Provider(HostedService::CloudflareR2 {})))]
#[case::bucket_self_hosted_where_its_row_names_a_machine(
    r#""files":{"bucket":{}}"#,
    r#","place":[{"workload":"bucket","on":"machine:web"}]"#,
    ServiceKind::ObjectStorage,
    || Ok(Hosting::Machine { engine: ServiceEngine::Seaweedfs, on: "machine:web".parse()? })
)]
#[case::database_at_an_environment_default(
    r#""db":{"postgres":{}}"#,
    r#","hosted":[{"google.cloudSql":{"project":"storage-team","region":"us-central1","tier":"db-custom-2-7680"}}]"#,
    ServiceKind::RelationalDatabase,
    || {
        let database = google::CloudSql { project: "storage-team".to_owned(), region: "us-central1".to_owned(), tier: "db-custom-2-7680".to_owned(), credential: None };
        Ok(Hosting::Provider(HostedService::GoogleCloudSql(database)))
    }
)]
#[case::redis_database(r#""sessions": { "kv": {} }"#, r#","selfHosted":["redis"]"#, ServiceKind::KeyValue, || Ok(Hosting::Machine { engine: ServiceEngine::Redis, on: "machine:web".parse()? }))]
fn environment_selects_the_host_or_service_engine(
    #[case] resources: &str,
    #[case] fields: &str,
    #[case] category: ServiceKind,
    #[case] want: fn() -> Result<Hosting, InvalidValue>,
) -> Result<(), Failure> {
    let text = document(&app("portfolio", &format!(r#","resources":{{{resources}}}"#)), &format!("{ONE}{fields}"));
    let placement = realized(&text)?;
    let got = placement.resources.instances.iter().filter(|instance| !instance.shares.is_empty()).map(|instance| (instance.category, &instance.placed.hosting)).collect::<Vec<_>>();
    assert_eq!(got, [(category, &want()?)], "resources {resources} with {fields}");
    Ok(())
}

#[test]
fn a_stream_uses_its_own_placement_when_its_outbox_uses_postgres() -> Result<(), Failure> {
    let source = app("portfolio", r#","resources":{"db":{"postgres":{}},"events":{"stream":{"database":"db"}}}"#);
    let text = document(
        &source,
        &format!(
            r#"{ONE},"instances":[{{"service":"stream","id":"instance:events","hosted":{{"digitalocean.postgres":{{"region":"fra1","size":"db-s-2vcpu-4gb"}}}}}}],"place":[{{"workload":"postgres","on":"machine:web"}}]"#
        ),
    );
    let placement = realized(&text)?;
    let got = placement
        .resources
        .instances
        .iter()
        .flat_map(|instance| instance.shares.iter().map(move |share| (share.native_name.as_str(), instance.category, &instance.placed.hosting)))
        .sorted_unstable_by_key(|(share, ..)| *share)
        .collect::<Vec<_>>();
    assert_eq!(
        got,
        [
            ("portfolio_db", ServiceKind::RelationalDatabase, &Hosting::Machine { engine: ServiceEngine::Postgres, on: "machine:web".parse()? }),
            (
                "portfolio_events",
                ServiceKind::RelationalDatabase,
                &Hosting::Provider(HostedService::DigitaloceanPostgres(digitalocean::Postgres { region: "fra1".to_owned(), size: "db-s-2vcpu-4gb".to_owned(), credential: None }))
            ),
        ]
    );
    Ok(())
}

#[rstest]
#[case::environment_providers_for_one_category(
    &document("", &format!(r#"{ONE},"hosted":[{{"cloudflare.objectStorage":{{}}}},{{"digitalocean.spaces":{{"region":"fra1"}}}}]"#)),
    &["`environment:production` hosted[1] <- `environment:production` hosted[0]"]
)]
#[case::backend_providers_for_one_category(
    r#"{"schema":"<version>","backend":"studio","hosted":[{"cloudflare.objectStorage":{}},{"cloudflare.objectStorage":{}}],
    "environments":[{"id":"environment:production","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}}]}]}"#,
    &["the backend hosted[1] <- the backend hosted[0]"]
)]
#[case::members_of_one_category(
    &document(&app("portfolio", r#","resources":{"files":{"bucket":{}}}"#), &format!(r#"{ONE},"selfHosted":["rustfs","rustfs"],"place":[{{"workload":"bucket","on":"machine:web"}}]"#)),
    &["`environment:production` selfHosted[1] <- `environment:production` selfHosted[0]", "`app:portfolio/bucket:files`"]
)]
fn conflicting_hosting_choices_for_one_category_are_refused(#[case] text: &str, #[case] want: &[&str]) -> Result<(), Failure> {
    assert_refused(planned(text)?, want, "two hosted or members of one category");
    Ok(())
}

// --- [SCHEDULING]

#[test]
fn cluster_environment_reports_its_scheduling_beside_each_other_fault() -> Result<(), Failure> {
    let long = "d".repeat(48);
    let text = document(
        &app("portfolio", &format!(r#","resources":{{"{long}":{{"postgres":{{}}}}}}"#)),
        &format!(r#"{ONE},"scheduling":"cluster","daemons":[{{"id":"daemon:sync","command":["sync"],"keep":{{"start":"login"}}}}]"#),
    );
    assert_refused(planned(&text)?, &["`environment:production` scheduling", &format!("`app:portfolio/database:{long}`"), "`daemon:sync` keep.start"], "an environment under `cluster`");
    Ok(())
}
