use core::assert_matches;
use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bollard_stubs::models::{ContainerCreateBody, ContainerUpdateBody, NetworkCreateRequest, VolumeCreateRequest};
use nonempty_collections::{NEVec, nev};
use oci_spec::OciSpecError;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_deployment::inventory::Inventory;
use zirbana_deployment::report::local::Action;
use zirbana_deployment::report::{Local, Plan, Scope};
use zirbana_docker::container::Wanted;
use zirbana_docker::guest::Guest;
use zirbana_docker::rollout::{ProjectObservation, Steps};
use zirbana_document::error::{DocumentError, Refusal, Subject};
use zirbana_document::host::{self, Os, SYSTEM};
use zirbana_document::identity::{Kind, ProcessReference};
use zirbana_document::literal;
use zirbana_document::names::Name;
use zirbana_document::registry::Registry;
use zirbana_document::secret::Secret;
use zirbana_image::acquisition::{Image, ImageSource, RegistryAuth};
use zirbana_image::registry::{AuthConfig, AuthConfigError};
use zirbana_plan::error::{PlacementConflict, ScheduleError};
use zirbana_plan::folder::EngineHome;
use zirbana_plan::placement::placed;
use zirbana_plan::resources::resolved;
use zirbana_plan::scheduling::{Evidence, Limits, Resource, Workload};
use zirbana_plan::secrets::unheld;
use zirbana_supervisor::error::SupervisorError;
use zirbana_supervisor::housekeeping::{Install, timer};
use zirbana_supervisor::jobs::{Act, Change, JobKey, State};

use crate::document::decode;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("placement refused the case, first {}", .0.first())]
    Refused(NEVec<Refusal>),
    #[error(transparent)]
    Value(#[from] Refusal),
    #[error(transparent)]
    Digest(#[from] OciSpecError),
    #[error(transparent)]
    Auth(#[from] AuthConfigError),
    #[error(transparent)]
    Schedule(#[from] ScheduleError),
    #[error(transparent)]
    Supervisor(#[from] SupervisorError),
    #[error("the document holds no environment")]
    Absent,
    #[error("the plan does not report {0}")]
    Plan(&'static str),
    #[error("the auth config holds no credential")]
    Unheld,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn signed(reference: &str, host: &str) -> Result<ImageSource, Failure> {
    let held = r#"{"auths":{"ghcr.io":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="}}}"#.parse::<AuthConfig>()?;
    let credential = held.auths.into_values().next().ok_or(Failure::Unheld)?;
    Ok(ImageSource { reference: reference.to_owned(), signer: Some(RegistryAuth { host: Registry::try_new(host)?, credential }) })
}

fn unsigned(reference: String) -> ImageSource { ImageSource { reference, signer: None } }

#[track_caller]
fn assert_fields<const N: usize>(report: &Value, expected: [(&str, Value); N]) {
    assert_eq!(expected.each_ref().map(|(path, _)| (*path, report.pointer(path))), expected.each_ref().map(|(path, value)| (*path, Some(value))), "report fields");
}

#[track_caller]
fn assert_conflicts<T: core::fmt::Debug>(result: Result<T, ScheduleError>, expected: &[PlacementConflict]) {
    assert_matches!(&result, Err(ScheduleError::Conflicts(conflicts)) if conflicts.as_slice() == expected, "expected {expected:?}");
}

// --- [SECRETS]

#[rstest]
#[case::first_set_held_whole(&["API_KEY", "ROOT_KEY"], vec![])]
#[case::second_set_held_whole(&["CLIENT_ID", "CLIENT_SECRET", "ROOT_KEY"], vec![])]
#[case::half_of_a_set(&["CLIENT_SECRET", "ROOT_KEY"], vec![Secret::credential(None, &[&["API_KEY"], &["CLIENT_ID", "CLIENT_SECRET"]])])]
#[case::each_unheld_secret_refused(&[], vec![Secret::Named(literal!(VariableName, "ROOT_KEY")), Secret::credential(None, &[&["API_KEY"], &["CLIENT_ID", "CLIENT_SECRET"]])])]
fn credentials_require_one_complete_set_and_keep_each_missing_recipient(#[case] held: &[&str], #[case] refused: Vec<Secret>) {
    let machine = |name| Subject::Thing { kind: Kind::Machine, name };
    let primary = machine(literal!(Name, "primary"));
    let standby = machine(literal!(Name, "standby"));
    let alternatives = Secret::credential(None, &[&["API_KEY"], &["CLIENT_ID", "CLIENT_SECRET"]]);
    let wanted = [(Secret::Named(literal!(VariableName, "ROOT_KEY")), Subject::Backend), (alternatives.clone(), primary.clone()), (alternatives, standby.clone())];
    let expected = refused
        .into_iter()
        .flat_map(|secret| {
            let owners = match secret {
                Secret::Named(_) => [Some(Subject::Backend), None],
                Secret::Credential { .. } => [Some(primary.clone()), Some(standby.clone())],
            };
            owners.into_iter().flatten().map(move |subject| Refusal::Unresolved { subject, names: Subject::Secret(secret.clone()), within: Box::new(Subject::Local) })
        })
        .collect();
    assert_eq!(unheld(wanted, |name| held.contains(&name), &Subject::Local), NEVec::try_from_vec(expected).map_or(Ok(()), Err), "held {held:?}");
}

// --- [INSTALL]

#[rstest]
#[case::unloaded_with_files(Some(State::Unloaded), Some(false), Action::Load)]
#[case::loaded_with_changed_service(Some(State::Loaded), Some(true), Action::Reload)]
#[case::loaded_with_missing_service(Some(State::Loaded), None, Action::Reload)]
#[case::loaded_with_matching_files(Some(State::Loaded), Some(false), Action::Unchanged)]
#[case::offline_with_missing_service(None, None, Action::Write)]
#[case::offline_with_matching_files(None, Some(false), Action::Unchanged)]
fn timer_effect_depends_on_native_state_and_both_unit_files(#[case] state: Option<State>, #[case] service_changed: Option<bool>, #[case] expected: Action) -> Result<(), Failure> {
    let home = EngineHome::User(Path::new("/home/dev"));
    let desired = timer(Os::Linux, home)?;
    let held = desired
        .iter()
        .filter_map(|(path, file)| {
            let bytes = match (path.extension().and_then(std::ffi::OsStr::to_str), service_changed) {
                (Some("service"), Some(true)) => b"[Service]\nExecStart=/usr/bin/false\n".to_vec(),
                (Some("service"), None) => return None,
                _ => file.bytes.clone(),
            };
            Some((path.clone(), bytes))
        })
        .collect();
    let install = Install::plan(home, false, desired.clone(), &held, state);
    let wanted = match expected {
        Action::Load => Act::Load(desired),
        Action::Reload => Act::Reload(desired),
        Action::Write => Act::Write(desired),
        _ => Act::Unchanged,
    };
    assert_eq!(install.timer.act, wanted, "{state:?} with service edit {service_changed:?}");

    let document = decode(r#"{"schema":"<version>","backend":"tools"}"#)?;
    let resources = resolved(&document, Os::Linux).map_err(Failure::Refused)?;
    let report = Plan::local(&document, &resources, &Local { install: vec![install], ..Local::default() }, None);
    let apply = match report.scope {
        Scope::Local { apply, .. } => Ok(apply),
        Scope::Named { .. } => Err(Failure::Plan("local effects")),
    }?;
    assert_eq!(
        apply.engine.iter().map(|effect| (effect.kind, effect.change)).collect::<Vec<_>>(),
        [(zirbana_deployment::report::local::Resource::Engine, Action::Unchanged), (zirbana_deployment::report::local::Resource::Timer, expected),],
        "the engine copy and timer have separate states"
    );
    Ok(())
}

// --- [LOCAL]

#[rstest]
#[case::never_made(Guest::Make, "start", "start")]
#[case::stopped(Guest::Made { running: false, edits: None }, "start", "start")]
#[case::running(Guest::Made { running: true, edits: None }, "unchanged", "unchanged")]
#[case::stopped_at_another_size(Guest::Made { running: false, edits: Some(nev![".memory = \"2147483648\"".to_owned()]) }, "editAndStart", "edit and start")]
fn guest_line_names_the_first_effect(#[case] guest: Guest, #[case] wire: &str, #[case] words: &str) -> Result<(), Failure> {
    let document = decode(r#"{"schema":"<version>","backend":"tools"}"#)?;
    let resources = resolved(&document, SYSTEM).map_err(Failure::Refused)?;
    let local = Local { guest: Some(guest), ..Local::default() };
    let plan = Plan::local(&document, &resources, &local, None);
    assert_fields(&serde_json::to_value(&plan)?, [("/apply/guest", json!(wire))]);
    assert_eq!(plan.to_string().lines().take(3).collect::<Vec<_>>(), ["tools / local", "Apply", &format!("guest: {words}")]);
    Ok(())
}

#[test]
fn local_plan_prints_each_change_in_the_order_apply_takes() -> Result<(), Failure> {
    let document = decode(r#"{"schema":"<version>","backend":"tools"}"#)?;
    let resources = resolved(&document, SYSTEM).map_err(Failure::Refused)?;
    let change = |name: &str, scope, act| Change { job: JobKey::new(name.to_owned(), scope), act, upload: None, ready: None };
    let member = "sha256:5dc9978190a960d97093daa31428391acc282501de334a24f7b73d58063d901e";
    let blank = Image { name: String::new(), digest: member.parse()?, source: unsigned(String::new()) }.selector();
    let wanted = |name: &str| Wanted { name: name.to_owned(), body: ContainerCreateBody::default(), started: true, gate: None, image: blank.clone(), uploads: Vec::new() };
    let app = "sha256:9a8b7c6d5e4f30211f2e3d4c5b6a79880f1e2d3c4b5a69788796a5b4c3d2e1f0";
    let acquisitions = vec![
        Image { name: member.to_owned(), digest: member.parse()?, source: unsigned(format!("ghcr.io/bsamiee/zirbana-postgres:19@{member}")) },
        Image { name: "ghcr.io/bsamiee/app:1".to_owned(), digest: app.parse()?, source: signed("ghcr.io/bsamiee/app:1", "ghcr.io")? },
    ];
    let containers = Steps {
        prepared: vec![
            zirbana_docker::rollout::Change::CreateNetwork(Box::new(NetworkCreateRequest { name: "zirbana.tools.local".to_owned(), ..NetworkCreateRequest::default() })),
            zirbana_docker::rollout::Change::CreateVolume { name: "zirbana.tools.local.postgres".to_owned(), body: Box::<VolumeCreateRequest>::default() },
            zirbana_docker::rollout::Change::Remove { name: "zirbana.tools.local.old".to_owned(), id: "old".to_owned() },
        ],
        waves: vec![
            vec![
                zirbana_docker::rollout::Change::Create(Box::new(wanted("zirbana.tools.local.postgres"))),
                zirbana_docker::rollout::Change::Recreate { id: "cache".to_owned(), wanted: Box::new(wanted("zirbana.tools.local.cache")) },
                zirbana_docker::rollout::Change::Update { name: "zirbana.tools.local.queue".to_owned(), id: "queue".to_owned(), body: Box::<ContainerUpdateBody>::default() },
                zirbana_docker::rollout::Change::Unchanged { name: "zirbana.tools.local.mail".to_owned() },
            ],
            vec![zirbana_docker::rollout::Change::Create(Box::new(wanted("zirbana.tools.local.postgres-pgbouncer")))],
        ],
        cleared: vec![zirbana_docker::rollout::Change::RemoveNetwork { name: "zirbana.tools.other".to_owned(), id: "other-network".to_owned() }],
        ..Steps::default()
    };
    let removed = BTreeSet::from([PathBuf::from("/etc/systemd/system/zirbana.tools.local.sync.service")]);
    let daemons = vec![
        vec![change("zirbana.tools.local.sync", host::Scope::System, Act::Remove(removed))],
        vec![
            change("zirbana.tools.local.sync", host::Scope::User, Act::Load(BTreeMap::new())),
            change("zirbana.tools.local.relay", host::Scope::User, Act::Reload(BTreeMap::new())),
            change("zirbana.tools.local.backfill", host::Scope::User, Act::Write(BTreeMap::new())),
            change("zirbana.tools.local.exporter", host::Scope::User, Act::Unchanged),
        ],
    ];
    let install = vec![
        Install { version: "1.4.2".to_owned(), differs: true, timer: change("zirbana.tend", host::Scope::User, Act::Reload(BTreeMap::new())) },
        Install { version: "1.4.2".to_owned(), differs: false, timer: change("zirbana.tend.system", host::Scope::System, Act::Load(BTreeMap::new())) },
    ];
    let guest = Guest::Made { running: true, edits: Some(nev![".param.release = \"29.10.1\"".to_owned()]) };
    let restarted = vec!["zirbana.tools.local.cache".to_owned(), "builder".to_owned()];
    let local = Local { guest: Some(guest), restarted, install, acquisitions, containers: Some(containers), daemons, services: Vec::new(), deferred_services: false };
    let plan = Plan::local(&document, &resources, &local, None);
    let (text, report) = (plan.to_string(), serde_json::to_value(&plan)?);
    let rows = report.to_string();
    let shown = [&text, &rows].iter().any(|printed| printed.contains("Aladdin") || printed.contains("open sesame"));
    assert!(!shown, "a pull signed by `ghcr.io` as `Aladdin` with `open sesame` printed {text}{rows}");
    let expected = [
        ("image", format!("ghcr.io/bsamiee/zirbana-postgres:19@{member}"), "pull"),
        ("image", "ghcr.io/bsamiee/app:1 signed by ghcr.io".to_owned(), "pull"),
        ("network", "zirbana.tools.local".to_owned(), "create"),
        ("volume", "zirbana.tools.local.postgres".to_owned(), "create"),
        ("container", "zirbana.tools.local.old".to_owned(), "remove"),
        ("container", "zirbana.tools.local.postgres".to_owned(), "create"),
        ("container", "zirbana.tools.local.cache".to_owned(), "recreate"),
        ("container", "zirbana.tools.local.queue".to_owned(), "update"),
        ("container", "zirbana.tools.local.mail".to_owned(), "unchanged"),
        ("container", "zirbana.tools.local.postgres-pgbouncer".to_owned(), "create"),
        ("network", "zirbana.tools.other".to_owned(), "remove"),
    ];
    let actions = expected.each_ref().map(|(kind, name, change)| json!({"kind":kind, "name":name, "change":change}));
    assert_fields(
        &report,
        [
            ("/apply/guest", json!("restart")),
            (
                "/apply/restarted",
                json!([
                    {"kind":"container", "name":"zirbana.tools.local.cache", "change":"restart"},
                    {"kind":"container", "name":"builder", "change":"restart"},
                ]),
            ),
            (
                "/apply/engine",
                json!([
                    {"kind":"engine", "name":"1.4.2 user", "change":"write"},
                    {"kind":"timer", "name":"zirbana.tend", "change":"reload"},
                    {"kind":"engine", "name":"1.4.2 system", "change":"unchanged"},
                    {"kind":"timer", "name":"zirbana.tend.system", "change":"load"},
                ]),
            ),
            ("/apply/containers", json!(actions)),
            (
                "/apply/daemons",
                json!([
                    {"kind":"daemon", "name":"zirbana.tools.local.sync", "change":"remove"},
                    {"kind":"daemon", "name":"zirbana.tools.local.sync", "change":"load"},
                    {"kind":"daemon", "name":"zirbana.tools.local.relay", "change":"reload"},
                    {"kind":"daemon", "name":"zirbana.tools.local.backfill", "change":"write"},
                    {"kind":"daemon", "name":"zirbana.tools.local.exporter", "change":"unchanged"},
                ]),
            ),
        ],
    );
    assert_eq!(text.lines().skip_while(|line| !line.starts_with("image ")).take(expected.len()).collect::<Vec<_>>(), expected.map(|(kind, name, change)| format!("{kind} {name}: {change}")),);
    Ok(())
}

#[test]
fn local_plan_whose_docker_does_not_answer_plans_its_containers_once_it_does() -> Result<(), Failure> {
    let document = decode(
        r#"{"schema":"<version>","backend":"tools","apps":[
        {"id":"app:web","source":{"node":{"folder":"./web"}},
         "needs":{"db":{"postgres":{}},"messages":{"queue":{"name":"inbox"}}},"settings":{"private":"secret","banner":{"setting":"value withheld"}},
         "processes":{"web":{"port":4000,"keep":{"ready":{"http":"/ready"}}}}},
        {"id":"app:jobs","source":{"python":{"folder":"./jobs"}},"needs":{"db":{"postgres":{}},"messages":{"receive":{"queue":{"queue":{"name":"inbox"}}}}}}
    ]}"#,
    )?;
    let resources = resolved(&document, SYSTEM).map_err(Failure::Refused)?;
    let daemon = Change { job: JobKey::new("zirbana.tools.local.sync".to_owned(), host::Scope::User), act: Act::Load(BTreeMap::new()), upload: None, ready: None };
    let local = Local { daemons: vec![vec![daemon]], services: vec![literal!(Name, "main-app-web-db")], deferred_services: true, ..Local::default() };
    let plan = Plan::local(&document, &resources, &local, None);
    let rows = serde_json::to_value(&plan)?;
    assert_fields(
        &rows,
        [
            ("/observed", Value::Null),
            ("/apply/containers", Value::Null),
            ("/apply/services/0", json!({"kind":"service","name":"main-app-web-db","change":"deferred"})),
            ("/apply/daemons/0/change", json!("load")),
            ("/up", json!(["jobs", "web"])),
            ("/exec/web", json!(["main-app-jobs-db", "main-app-web-db"])),
            ("/applications/web/needs/db/instance", json!("main-app-web-db")),
            ("/applications/web/needs/messages/role", json!("sender")),
            ("/applications/jobs/needs/messages/role", json!("receiver")),
            ("/applications/web/settings/ZIRBANA_PRIVATE/input", json!("ZIRBANA_APP_WEB__PRIVATE")),
            ("/applications/web/processes/web/policy/ready/http", json!(":4000/ready")),
            ("/applications/jobs/processes/web/unavailable", json!("app `jobs` process `web` of `app:jobs` requires an explicit entry")),
        ],
    );
    let instances = rows.get("instances").and_then(Value::as_array).ok_or(Failure::Plan("service instances"))?;
    let instance = |name| instances.iter().find(|instance| instance.get("name").and_then(Value::as_str) == Some(name));
    let home = instance("main-app-jobs-db").ok_or(Failure::Plan("the receiver's database"))?;
    let forwarding = instance("main-app-web-db").ok_or(Failure::Plan("the sender's database"))?;
    assert_eq!(home.pointer("/shares/0/queues"), Some(&json!([{"name":"inbox","retention":"7d".parse::<zirbana_document::measure::Duration>()?,"senders":[]}])));
    assert_eq!(forwarding.pointer("/shares/0/queues"), Some(&json!([{"name":"inbox","receiver":"jobs"}])));
    assert_eq!(forwarding.pointer("/shares/0/roles/mover"), Some(&json!(["web_db_mover"])));
    let text = plan.to_string();
    assert!(text.contains("once Docker answers") && text.contains("main-app-web-db:5432"));
    assert!(!text.contains("value withheld") && !rows.to_string().contains("value withheld"));

    let observed = ProjectObservation {
        containers: serde_json::from_value(json!([
            {"Config":{"Labels":{"zirbana.application":"web.web","zirbana.name":"app-container"}},
             "State":{"Status":"running","Running":true,"ExitCode":0,"Health":{"Status":"healthy"}},
             "NetworkSettings":{"Ports":{"4000/tcp":[{"HostIp":"127.0.0.1","HostPort":"42001"},{"HostIp":"::1","HostPort":"42001"}]}}},
            {"Config":{"Labels":{"zirbana.name":"previous-task"}},
             "State":{"Status":"exited","Running":false,"ExitCode":17},
             "NetworkSettings":{"Ports":{"4000/tcp":[{"HostIp":"127.0.0.1","HostPort":"42000"}]}}}
        ]))?,
        ..ProjectObservation::default()
    };
    let available = Local { containers: Some(Steps::default()), deferred_services: false, ..local };
    let answer = Plan::local(&document, &resources, &available, Some(&observed));
    assert_fields(
        &serde_json::to_value(answer)?,
        [
            ("/apply/containers", json!([])),
            ("/apply/services/0/change", json!("reconcile")),
            (
                "/observed",
                json!({
                    "web.web":{"status":"running","health":"healthy","exitCode":null,"ports":{"4000/tcp":["127.0.0.1:42001","[::1]:42001"]}},
                    "previous-task":{"status":"exited","health":null,"exitCode":17,"ports":{}}
                }),
            ),
        ],
    );
    Ok(())
}

// --- [PLACED]

#[test]
fn named_plan_reports_only_placements_supported_by_capacity_and_private_paths() -> Result<(), Failure> {
    let document = decode(&format!(
        r#"{{"schema":"<version>","backend":"studio","forms":["doppler.project","cloudflare.r2"],
        "apps":[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},
            "needs":{{"db":{{"postgres":{{"extensions":[{{"name":"vector","version":"0.8.7"}}],"settings":{{"statement_timeout":"2s","jit":false}}}}}},"files":{{"bucket":{{}}}}}},
            "settings":{{"banner":{{"setting":"base banner"}}}},
            "processes":{{"web":{{"port":3000,"memory":"512MiB","cpus":2}},"work":{{"entry":["node","dist/work.js","--queue","mail jobs"],"once":true,"gpus":1}}}}}}],
        "environments":[{{"id":"environment:production","label":"prod","zone":{{"cloudflare.zone":{{"id":"zone:example.com"}}}},"forms":["cloudflare.r2"],
            "settings":[{{"app":"app:portfolio","values":{{"banner":"environment banner"}}}}],
            "machines":[{{"id":"machine:web","capacity":{{"ssh":{{"host":"203.0.113.7"}}}}}},{{"id":"machine:box","capacity":{{"ssh":{{"host":"203.0.113.8"}}}}}}],
            "networks":[{{"name":"office","blocks":["10.20.0.0/16"],"subnets":[
                {{"cidr":"10.20.1.0/24","machines":["machine:web"]}},
                {{"cidr":"10.20.2.0/24","machines":["machine:box"]}}
            ]}}],
            "instances":[{{"part":"postgres","id":"instance:main"}}],
            "containers":[{{"id":"container:search","image":"busybox@sha256:{}","port":8080}},{{"id":"container:index","image":"ghcr.io/bsamiee/index:2"}}],
            "routes":[{{"target":"container:search","subdomain":"search"}},{{"target":{{"app":"app:portfolio","process":"web"}},"subdomain":"api","path":"/v1"}}],
            "daemons":[{{"id":"daemon:sync","command":["sync"]}}],
            "place":[{{"thing":{{"app":"app:portfolio","process":"web"}},"on":["machine:web","machine:box"],"replicas":3}},{{"thing":{{"app":"app:portfolio","process":"work"}},"on":"machine:box"}},
                     {{"thing":"instance:main","on":"machine:box"}},{{"thing":"container:search","on":"machine:box"}},{{"thing":"container:index","on":"machine:web"}},
                     {{"thing":"daemon:sync","on":"machine:web"}}]}}]}}"#,
        "8".repeat(64),
    ))?;
    let environment = document.environments.first().ok_or(Failure::Absent)?;
    let candidates = placed(&document, environment).map_err(Failure::Refused)?;
    let (web, box_host) = (literal!(Name, "web"), literal!(Name, "box"));
    let available = Limits { available: true, disk_bytes: Some(128 << 30), ..Limits::default() };
    let evidence = Evidence {
        machines: BTreeMap::from([
            (web.clone(), Limits { cpus: Some(2), memory_bytes: Some(512 << 20), gpus: Some(0), ..available.clone() }),
            (box_host.clone(), Limits { cpus: Some(4), memory_bytes: Some(1 << 30), gpus: Some(1), ..available }),
        ]),
        addresses: BTreeMap::from([(web.clone(), BTreeSet::from([Ipv4Addr::new(10, 20, 1, 7).into()])), (box_host.clone(), BTreeSet::from([Ipv4Addr::new(10, 20, 2, 8).into()]))]),
        ..Evidence::default()
    };
    let placement = candidates.schedule(&document, environment, evidence.clone())?.solve(None)?;
    let (busybox, index) = (format!("docker.io/library/busybox@sha256:{}", "8".repeat(64)), "ghcr.io/bsamiee/index:2");
    let images = vec![
        Image { name: index.to_owned(), digest: format!("sha256:{}", "9".repeat(64)).parse()?, source: signed(index, "ghcr.io")? },
        Image { name: busybox.clone(), digest: format!("sha256:{}", "8".repeat(64)).parse()?, source: unsigned(busybox) },
    ];
    let plan = Plan::named(&document, environment, &placement, &images, Inventory::default());
    let text = plan.to_string();
    let rendered = serde_json::to_value(&plan)?;
    for output in [&text, &rendered.to_string()] {
        assert!(!["Aladdin", "open sesame", "base banner", "environment banner"].into_iter().any(|value| output.contains(value)), "{output}");
    }
    let main = plan.instances.iter().find(|service| service.name.as_ref() == "main").ok_or(Failure::Plan("the declared PostgreSQL instance"))?;
    assert_fields(
        &serde_json::to_value(main)?,
        [
            ("/id", json!("instance:main")),
            ("/on", json!("box")),
            ("/ready/6432/exec/0", json!("psql")),
            ("/shares/0/extensions", json!([{"name":"vector","version":"0.8.7"}])),
            ("/shares/0/settings", json!({"statement_timeout":"2s","jit":false})),
        ],
    );
    assert_fields(
        &rendered,
        [
            ("/scope", json!("named")),
            ("/applications/portfolio/needs/db/instance", json!("main")),
            ("/applications/portfolio/needs/db/owner", json!("portfolio.db")),
            ("/applications/portfolio/settings/ZIRBANA_BANNER/source", json!("environment")),
            ("/applications/portfolio/processes/web/on", json!({"box":2,"web":1})),
            ("/applications/portfolio/processes/web/port", json!(3000)),
            ("/applications/portfolio/processes/web/unavailable", Value::Null),
            ("/applications/portfolio/processes/work/on", json!({"box":1})),
            ("/applications/portfolio/processes/work/gpus", json!(1)),
            ("/applications/portfolio/processes/work/once", json!(true)),
            ("/applications/portfolio/processes/work/entry", json!(["node", "dist/work.js", "--queue", "mail jobs"])),
            ("/privatePaths", json!({"machine:web":{"machine:box":{"network":"office","source":"10.20.1.0/24","destination":"10.20.2.0/24","observed":"10.20.2.8"}}})),
            (
                "/routes",
                json!([
                    {"name":"prod-api.example.com/v1","to":"portfolio.web","visibility":"public"},
                    {"name":"prod-search.example.com","to":"container:search","visibility":"public"},
                    {"name":"prod.example.com","to":"portfolio.web","visibility":"public"},
                ]),
            ),
            ("/images/0", json!({"reference":format!("docker.io/library/busybox@sha256:{}", "8".repeat(64)),"registry":null,"digest":format!("sha256:{}", "8".repeat(64))})),
            ("/images/1", json!({"reference":index,"registry":"ghcr.io","digest":format!("sha256:{}", "9".repeat(64))})),
            ("/daemons/0/on", json!("web")),
        ],
    );
    assert_eq!(
        plan.containers.iter().map(|container| (container.name.as_ref(), container.on.as_ref().map(Name::as_ref))).collect::<BTreeMap<_, _>>(),
        BTreeMap::from([("index", Some("web")), ("search", Some("box")),])
    );
    assert!(text.contains("once per release on box (1)") && text.contains("continuously on box (2), web (1)") && text.contains("extensions vector 0.8.7"), "{text}");

    let mut unobserved_gpu = evidence.clone();
    unobserved_gpu.machines.get_mut(&box_host).ok_or(Failure::Plan("the GPU host evidence"))?.gpus = None;
    let task = Workload::Process(ProcessReference { app: "app:portfolio".parse()?, process: literal!(Name, "work") });
    assert_conflicts(
        candidates.schedule(&document, environment, unobserved_gpu)?.solve(None),
        &[PlacementConflict::Capacity { machine: box_host.clone(), resource: Resource::Gpu, required: 1, observed: None }, PlacementConflict::Count { workload: task, copies: 1, assigned: 0 }],
    );

    let mut changed = evidence;
    changed.machines.get_mut(&web).ok_or(Failure::Plan("the public host evidence"))?.cpus = Some(1);
    changed.addresses.insert(box_host, BTreeSet::from([Ipv4Addr::new(192, 0, 2, 8).into()]));
    let server = Workload::Process(ProcessReference { app: "app:portfolio".parse()?, process: web.clone() });
    assert_conflicts(
        placement.admit(&document, &changed),
        &[
            PlacementConflict::Capacity { machine: web.clone(), resource: Resource::Cpu, required: 2, observed: Some(1) },
            PlacementConflict::Unreachable { workload: server, machine: web, dependency: Workload::Instance(literal!(Name, "main")) },
        ],
    );
    Ok(())
}
