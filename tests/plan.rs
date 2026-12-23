use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bollard_stubs::models::{ContainerCreateBody, ContainerUpdateBody, NetworkCreateRequest, VolumeCreateRequest};
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::errors::{Refusal, Subject};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::DocumentError;
use zirbana::reference::{Kind, ProcessReference};
use zirbana_deployment::accounts::credentials::{Secret, TAILSCALE};
use zirbana_deployment::accounts::requirements::unheld;
use zirbana_deployment::development::cleanup::{Installation, timer};
use zirbana_deployment::host::SYSTEM;
use zirbana_deployment::host::paths::EngineHome;
use zirbana_deployment::inventory::Inventory;
use zirbana_deployment::machines::daemons::{manager, service};
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_deployment::report::local::Action;
use zirbana_deployment::report::{Local, Plan, Scope};
use zirbana_docker::containers::comparison::Difference;
use zirbana_docker::projects::Observation;
use zirbana_docker::{ContainerSpec, ImageReference, Project};
use zirbana_machine::Machine;
use zirbana_placement::PlanError;
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::placement::placed;
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement::scheduling::{Evidence, Limits, Resource, Workload};
use zirbana_registry::credentials::HostCredential;
use zirbana_registry::{Credential, PinnedImage};
use zirbana_service_manager::{FileKind, Manager, ProcessState, ServiceError, ServiceId, ServiceManager, ServiceStatus};
use zirbana_ssh_tests::with_host;

use crate::fixtures::decode;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("placement refused the case, first {}", .0.first())]
    Refused(NEVec<Refusal>),
    #[error(transparent)]
    Value(#[from] Refusal),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error(transparent)]
    Service(#[from] ServiceError),
    #[error("the service manager refused the local daemons, first {}", .0.first())]
    Daemons(NEVec<ServiceError>),
    #[error("the plan does not report {0}")]
    Missing(&'static str),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn signed(reference: &str, host: &str, digest: &str) -> Result<PinnedImage, Box<dyn Error>> {
    let credential = Credential::new("registry-reader".to_owned(), "pull-only-fixture".into());
    Ok(PinnedImage { reference: reference.to_owned(), digest: digest.parse()?, credential: Some(HostCredential { host: host.parse()?, credential }) })
}

#[track_caller]
fn assert_fields<const N: usize>(report: &Value, expected: &[(&str, Value); N]) {
    assert_eq!(expected.each_ref().map(|(path, _)| (*path, report.pointer(path))), expected.each_ref().map(|(path, value)| (*path, Some(value))), "report fields");
}

#[track_caller]
fn assert_conflicts<T: core::fmt::Debug>(result: &Result<T, PlanError>, expected: &[PlacementConflict]) {
    assert_matches!(result, Err(PlanError::Conflicts(conflicts)) if conflicts.as_ref().as_slice() == expected, "expected {expected:?}");
}

// --- [SECRETS]

#[rstest]
#[case::single_key(&["EU_TAILSCALE_API_KEY", "ROOT_KEY"], &[])]
#[case::client_pair_without_backend_key(&["EU_TAILSCALE_OAUTH_CLIENT_ID", "EU_TAILSCALE_OAUTH_CLIENT_SECRET"], &["backend"])]
#[case::credentials_from_two_scopes(&["EU_TAILSCALE_OAUTH_CLIENT_ID", "US_TAILSCALE_OAUTH_CLIENT_SECRET", "ROOT_KEY"], &["primary", "standby"])]
#[case::no_credentials(&[], &["backend", "primary", "standby"])]
fn credentials_require_one_complete_set_in_scope_and_keep_each_missing_owner(#[case] held: &[&str], #[case] missing: &[&str]) -> Result<(), Failure> {
    let root = Secret::Named(literal!(VariableName, "ROOT_KEY"));
    let account = Secret::credential(Some(&literal!(VariableName, "EU")), TAILSCALE);
    let owner = |name: &str| match name {
        "backend" => Ok((root.clone(), Subject::Backend)),
        name => Ok::<_, Refusal>((account.clone(), Subject::Thing { kind: Kind::Machine, name: Name::try_new(name)? })),
    };
    let wanted = [owner("backend")?, owner("primary")?, owner("standby")?];
    let expected = missing
        .iter()
        .map(|name| owner(name).map(|(secret, subject)| Refusal::Unresolved { subject, names: Subject::Secret(secret.to_string()), within: Box::new(Subject::Local) }))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(unheld(wanted, |name| held.contains(&name), false, &Subject::Local), NEVec::try_from_vec(expected).map_or(Ok(()), Err), "held {held:?}");
    Ok(())
}

// --- [INSTALL]

#[rstest]
#[case::unloaded_with_matching_units(Some(false), None, Action::Unchanged, Action::Load)]
#[case::loaded_with_changed_service(Some(true), Some((FileKind::Service, Some("[Service]\nExecStart=/usr/bin/false\n"))), Action::Unchanged, Action::Reload)]
#[case::loaded_with_changed_timer(Some(true), Some((FileKind::Timer, Some("[Timer]\nOnCalendar=hourly\n"))), Action::Unchanged, Action::Reload)]
#[case::loaded_with_missing_service(Some(true), Some((FileKind::Service, None)), Action::Unchanged, Action::Reload)]
#[case::changed_engine_with_matching_loaded_timer(Some(true), None, Action::Write, Action::Unchanged)]
#[case::offline_with_missing_service(None, Some((FileKind::Service, None)), Action::Unchanged, Action::Write)]
#[case::offline_with_matching_units(None, None, Action::Unchanged, Action::Unchanged)]
#[tokio::test]
async fn timer_effect_depends_on_native_state_and_both_unit_files(
    #[case] active: Option<bool>,
    #[case] edited: Option<(FileKind, Option<&'static str>)>,
    #[case] engine: Action,
    #[case] expected: Action,
) -> Result<(), Box<dyn Error>> {
    let home = EngineHome::User(Path::new("/home/dev"));
    let services = ServiceManager { manager: Manager::Systemd, ..manager(Machine::Local, Path::new("/home/dev")) };
    let desired = services.schedule_files(&timer(&services, home)?)?;
    let held = desired
        .iter()
        .filter_map(|(path, file)| {
            let bytes = match edited {
                Some((kind, replacement)) if kind == file.kind => replacement?.as_bytes(),
                _ => file.bytes.as_slice(),
            };
            Some((path.display().to_string(), STANDARD.encode(bytes)))
        })
        .collect::<BTreeMap<_, _>>();
    let reply = move |command: &str| {
        let words = shlex::split(command).unwrap_or_default();
        let (activity, enrollment) = if active == Some(true) { ("active", "enabled") } else { ("inactive", "disabled") };
        match words.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["sh", "-c", script] if script.contains("/systemd/private") => (u32::from(active.is_none()), Vec::new()),
            ["sh", "-c", _, "sh", "files", paths @ ..] => {
                let files = paths.iter().filter_map(|path| Some(format!("{path}\0file\0{}\0", held.get(*path)?)));
                (0, files.collect::<String>().into_bytes())
            }
            [.., "show", "--property=ActiveState,UnitFileState", "--", _] => (0, format!("ActiveState={activity}\nUnitFileState={enrollment}\n").into_bytes()),
            [.., "list-timers", "--all", "--output=json", _] => (0, b"[]".to_vec()),
            [.., "show", _, "--", _] => (0, b"LoadState=loaded\nMainPID=0\nExecMainCode=0\nExecMainStatus=0\n".to_vec()),
            _ => (127, command.as_bytes().to_vec()),
        }
    };
    let install = with_host(reply, async |host| {
        let services = ServiceManager { machine: Machine::from(host), ..services };
        Ok(Installation { version: env!("CARGO_PKG_VERSION").to_owned(), differs: engine == Action::Write, timer: services.plan_schedule(&timer(&services, home)?).await? })
    })
    .await?;
    let wanted = match expected {
        Action::Load => zirbana_service_manager::plan::Action::Start(desired),
        Action::Reload => zirbana_service_manager::plan::Action::Restart(desired),
        Action::Write => zirbana_service_manager::plan::Action::Install(desired),
        _ => zirbana_service_manager::plan::Action::Unchanged,
    };
    assert_eq!(install.timer.action, wanted, "active {active:?} with unit edits {edited:?}");

    let document = decode(r#"{"schema":"<version>","backend":"tools"}"#)?;
    let resources = resolved(&document, Os::Linux).map_err(Failure::Refused)?;
    let report = Plan::local(&document, &resources, &Local { install: vec![install], ..Local::default() }, None);
    let apply = match report.scope {
        Scope::Local { apply, .. } => Ok(apply),
        Scope::Named { .. } => Err(Failure::Missing("local effects")),
    }?;
    assert_eq!(
        apply.engine.iter().map(|effect| (effect.kind, effect.change)).collect::<Vec<_>>(),
        [(zirbana_deployment::report::local::Resource::Engine, engine), (zirbana_deployment::report::local::Resource::Timer, expected)],
        "the engine copy and timer have separate states"
    );
    Ok(())
}

// --- [LOCAL]

#[test]
fn local_plan_prints_each_change_in_the_order_apply_takes() -> Result<(), Box<dyn Error>> {
    let document = decode(
        r#"{"schema":"<version>","backend":"tools","local":{"daemons":[
        {"id":"daemon:sync","command":["/bin/true"]},
        {"id":"daemon:relay","command":["/bin/true"],"after":["daemon:sync"]},
        {"id":"daemon:backfill","command":["/bin/true"],"scope":"system"},
        {"id":"daemon:exporter","command":["/bin/true"],"after":["daemon:relay"]}
    ]}}"#,
    )?;
    let resources = resolved(&document, Os::Linux).map_err(Failure::Refused)?;
    let change = |name: &str, scope, action| zirbana_service_manager::plan::Change { service: ServiceId::new(name.to_owned(), scope), action, upload: None, readiness: None };
    let member = "sha256:5dc9978190a960d97093daa31428391acc282501de334a24f7b73d58063d901e";
    let member_ref = format!("ghcr.io/bsamiee/zirbana-postgres:19@{member}");
    let member_image = PinnedImage::parse(&member_ref)?;
    let image = ImageReference::from(&member_image);
    let wanted = |name: &str| ContainerSpec {
        project: Project::new(NAMESPACE, "tools.local"),
        name: name.to_owned(),
        identity: name.to_owned(),
        image: Clone::clone(&image),
        body: ContainerCreateBody::default(),
        ..
    };
    let app = "sha256:9a8b7c6d5e4f30211f2e3d4c5b6a79880f1e2d3c4b5a69788796a5b4c3d2e1f0";
    let acquisitions = vec![member_image, signed("ghcr.io/bsamiee/app:1", "ghcr.io", app)?];
    let containers = zirbana_docker::projects::plan::Plan {
        create: vec![
            zirbana_docker::projects::plan::Change::CreateNetwork(Box::new(NetworkCreateRequest { name: "zirbana.tools.local".to_owned(), ..NetworkCreateRequest::default() })),
            zirbana_docker::projects::plan::Change::CreateVolume { name: "zirbana.tools.local.postgres".to_owned(), body: Box::<VolumeCreateRequest>::default() },
            zirbana_docker::projects::plan::Change::Remove { name: "zirbana.tools.local.old".to_owned(), id: "old".to_owned() },
        ],
        levels: vec![
            vec![
                zirbana_docker::projects::plan::Change::Create(Box::new(wanted("zirbana.tools.local.postgres"))),
                zirbana_docker::projects::plan::Change::Recreate { id: "cache".to_owned(), spec: Box::new(wanted("zirbana.tools.local.cache")), reasons: nev![Difference::IMAGE] },
                zirbana_docker::projects::plan::Change::Update { name: "zirbana.tools.local.queue".to_owned(), id: "queue".to_owned(), body: Box::<ContainerUpdateBody>::default() },
                zirbana_docker::projects::plan::Change::Unchanged { name: "zirbana.tools.local.mail".to_owned() },
            ],
            vec![zirbana_docker::projects::plan::Change::Create(Box::new(wanted("zirbana.tools.local.postgres-pgbouncer")))],
        ],
        remove: vec![zirbana_docker::projects::plan::Change::RemoveNetwork { name: "zirbana.tools.other".to_owned(), id: "other-network".to_owned() }],
        ..zirbana_docker::projects::plan::Plan::default()
    };
    let home = Path::new("/home/dev");
    let prefix = "zirbana.tools.local.";
    let exporter = resources.daemons.iter().find(|daemon| daemon.id.name().as_ref() == "exporter").ok_or(Failure::Missing("the exporter daemon"))?;
    let running = || ServiceStatus { process: ProcessState::Running { pid: core::num::NonZero::<u32>::MIN }, ..ServiceStatus::default() };
    let (user, system) = (zirbana_service_manager::Scope::User, zirbana_service_manager::Scope::System);
    let services = ServiceManager { manager: Manager::Systemd, ..manager(Machine::Local, home) };
    let observed = zirbana_service_manager::Observation {
        files: services.files(&service(prefix, exporter, home))?.into_iter().map(|(path, file)| (path, file.bytes)).collect(),
        services: BTreeMap::from([
            (ServiceId::new(format!("{prefix}sync"), system), running()),
            (ServiceId::new(format!("{prefix}relay"), user), running()),
            (ServiceId::new(format!("{prefix}exporter"), user), running()),
        ]),
        offline: BTreeSet::from([system]),
        ..zirbana_service_manager::Observation::default()
    };
    let wanted = resources.daemons.iter().map(|daemon| service(prefix, daemon, home)).collect::<Vec<_>>();
    let daemons = services.plan(prefix, &wanted, &observed).map_err(Failure::Daemons)?;
    let install = vec![
        Installation { version: "1.4.2".to_owned(), differs: true, timer: change("zirbana.prune", user, zirbana_service_manager::plan::Action::Restart(BTreeMap::new())) },
        Installation { version: "2.1.0".to_owned(), differs: false, timer: change("zirbana.prune.system", system, zirbana_service_manager::plan::Action::Start(BTreeMap::new())) },
    ];
    let guest = zirbana_lima::Change::Edit { running: true, settings: nev![".param.release = \"29.10.1\"".to_owned()] };
    let restarted = vec!["zirbana.tools.local.cache".to_owned(), "builder".to_owned()];
    let local = Local { guest: Some(guest), restarted, install, acquisitions, containers: Some(containers), daemons, services: Vec::new(), deferred_services: false };
    let plan = Plan::local(&document, &resources, &local, None);
    let (text, report) = (plan.to_string(), serde_json::to_value(&plan)?);
    let rows = report.to_string();
    let exposed = [&text, &rows].iter().any(|printed| printed.contains("registry-reader") || printed.contains("pull-only-fixture"));
    assert!(!exposed, "the pull reports its registry without exposing its credentials: {text}{rows}");
    let restarted_actions = [("container", "zirbana.tools.local.cache", "restart"), ("container", "builder", "restart")];
    let engine = [("engine", "1.4.2 user", "write"), ("timer", "zirbana.prune", "reload"), ("engine", "2.1.0 system", "unchanged"), ("timer", "zirbana.prune.system", "load")];
    let docker = [
        ("image", member_ref.as_str(), "pull"),
        ("image", "ghcr.io/bsamiee/app:1 with the credential of ghcr.io", "pull"),
        ("network", "zirbana.tools.local", "create"),
        ("volume", "zirbana.tools.local.postgres", "create"),
        ("container", "zirbana.tools.local.old", "remove"),
        ("container", "zirbana.tools.local.postgres", "create"),
        ("container", "zirbana.tools.local.cache", "recreate"),
        ("container", "zirbana.tools.local.queue", "update"),
        ("container", "zirbana.tools.local.mail", "unchanged"),
        ("container", "zirbana.tools.local.postgres-pgbouncer", "create"),
        ("network", "zirbana.tools.other", "remove"),
    ];
    let supervised = [
        ("daemon", "zirbana.tools.local.backfill", "write"),
        ("daemon", "zirbana.tools.local.sync", "remove"),
        ("daemon", "zirbana.tools.local.sync", "load"),
        ("daemon", "zirbana.tools.local.relay", "reload"),
        ("daemon", "zirbana.tools.local.exporter", "unchanged"),
    ];
    let stages = [restarted_actions.as_slice(), engine.as_slice(), docker.as_slice(), supervised.as_slice()];
    let groups = ["restarted", "engine", "containers", "daemons"].into_iter().zip(stages).map(|(group, entries)| {
        let actions = entries.iter().map(|(kind, name, action)| json!({"kind":kind, "name":name, "change":action})).collect::<Value>();
        (group, actions)
    });
    assert_eq!(report.get("apply"), Some(&groups.chain([("guest", json!("restart")), ("services", json!([]))]).collect::<Value>()), "structured local actions preserve each stage");
    let apply = text.lines().skip_while(|line| *line != "Apply").skip(1).take_while(|line| !line.starts_with("Up selects"));
    let expected = core::iter::once("guest: restart".to_owned()).chain(stages.into_iter().flatten().map(|(kind, name, action)| format!("{kind} {name}: {action}")));
    assert_eq!(apply.collect::<Vec<_>>(), expected.collect::<Vec<_>>(), "apply order for the guest, engine, Docker and supervised jobs");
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
    let services = vec![literal!(Name, "main-app-jobs-db"), literal!(Name, "main-app-web-db")];
    let local = Local { services, deferred_services: true, ..Local::default() };
    let plan = Plan::local(&document, &resources, &local, None);
    let rows = serde_json::to_value(&plan)?;
    assert_fields(
        &rows,
        &[
            ("/observed", Value::Null),
            ("/apply/containers", Value::Null),
            (
                "/apply/services",
                json!([
                    {"kind":"service","name":"main-app-jobs-db","change":"deferred"},
                    {"kind":"service","name":"main-app-web-db","change":"deferred"},
                ]),
            ),
            ("/up", json!(["jobs", "web"])),
            ("/exec/web", json!(["main-app-jobs-db", "main-app-web-db"])),
            ("/applications/web/needs/db/instance", json!("main-app-web-db")),
            ("/applications/web/needs/messages/role", json!("sender")),
            ("/applications/jobs/needs/messages/role", json!("receiver")),
            ("/applications/web/settings/ZIRBANA_PRIVATE/input", json!("ZIRBANA_APP_WEB__PRIVATE")),
            ("/applications/web/processes/web/policy/ready/http", json!(":4000/ready")),
            ("/applications/jobs/processes/web/unavailable", json!("process `web` of `app:jobs` requires an entry command")),
        ],
    );
    let instances = rows.get("instances").and_then(Value::as_array).ok_or(Failure::Missing("service instances"))?;
    let instance = |name| instances.iter().find(|instance| instance.get("name").and_then(Value::as_str) == Some(name));
    let home = instance("main-app-jobs-db").ok_or(Failure::Missing("the receiver's database"))?;
    let forwarding = instance("main-app-web-db").ok_or(Failure::Missing("the sender's database"))?;
    assert_fields(home, &[("/shares/0/owner", json!("jobs.db")), ("/shares/0/queues", json!([{"name":"inbox","retention":"168h","senders":[]}]))]);
    assert_fields(forwarding, &[("/shares/0/owner", json!("web.db")), ("/shares/0/queues", json!([{"name":"inbox","receiver":"jobs"}])), ("/shares/0/roles/mover", json!(["web_db_mover"]))]);
    let text = plan.to_string();
    assert!(text.contains("once Docker answers") && text.contains("main-app-web-db:5432"));
    assert!(!text.contains("value withheld") && !rows.to_string().contains("value withheld"));

    let observed = Observation {
        containers: serde_path_to_error::deserialize(json!([
            {"Config":{"Labels":{"zirbana.application":"web.web","zirbana.name":"app-container"}},
             "State":{"Status":"running","Running":true,"ExitCode":0,"Health":{"Status":"healthy"}},
             "NetworkSettings":{"Ports":{
                "4000/tcp":[{"HostIp":"127.0.0.1","HostPort":"42001"},{"HostIp":"::1","HostPort":"42002"},{"HostIp":"127.0.0.1","HostPort":"0"}],
                "4001/tcp":null
             }}},
            {"Config":{"Labels":{"zirbana.name":"previous-task"}},
             "State":{"Status":"exited","Running":false,"ExitCode":17},
             "NetworkSettings":{"Ports":{"4000/tcp":[{"HostIp":"127.0.0.1","HostPort":"42000"}]}}}
        ]))?,
        ..Observation::default()
    };
    let available = Local { containers: Some(zirbana_docker::projects::plan::Plan::default()), deferred_services: false, ..local };
    let answer = Plan::local(&document, &resources, &available, Some(&observed));
    let answer_text = answer.to_string();
    let observed_lines = answer_text.lines().skip_while(|line| *line != "Observed Docker containers").skip(1).take_while(|line| *line != "Desired topology");
    assert_eq!(observed_lines.collect::<Vec<_>>(), ["  previous-task exited, exit 17", "  web.web running, health healthy", "    4000/tcp at 127.0.0.1:42001, [::1]:42002"]);
    assert_fields(
        &serde_json::to_value(answer)?,
        &[
            ("/apply/containers", json!([])),
            (
                "/apply/services",
                json!([
                    {"kind":"service","name":"main-app-jobs-db","change":"reconcile"},
                    {"kind":"service","name":"main-app-web-db","change":"reconcile"},
                ]),
            ),
            (
                "/observed",
                json!({
                    "web.web":{"status":"running","health":"healthy","exitCode":null,"ports":{"4000/tcp":["127.0.0.1:42001","[::1]:42002"]}},
                    "previous-task":{"status":"exited","health":null,"exitCode":17,"ports":{}}
                }),
            ),
        ],
    );
    Ok(())
}

// --- [PLACED]

#[test]
fn named_plan_reports_only_placements_supported_by_capacity_and_private_paths() -> Result<(), Box<dyn Error>> {
    let document = decode(&format!(
        r#"{{"schema":"<version>","backend":"studio","forms":["doppler.project","cloudflare.r2"],
        "apps":[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},
            "needs":{{"db":{{"postgres":{{"extensions":[{{"name":"vector","version":"0.8.7"}}],"settings":{{"statement_timeout":"2s","jit":false}}}}}},"files":{{"bucket":{{}}}}}},
            "settings":{{"banner":{{"setting":"base banner"}}}},
            "processes":{{"web":{{"port":3000,"memory":"512MiB","cpus":2}},"work":{{"entry":["node","dist/work.js","--queue","mail jobs"],"once":true,"gpus":1}}}}}}],
        "environments":[{{"id":"environment:production","label":"prod","zone":{{"cloudflare.zone":{{"id":"zone:example.com"}}}},"forms":["cloudflare.r2"],
            "settings":[{{"app":"app:portfolio","values":{{"banner":"environment banner"}}}}],
            "machines":[{{"id":"machine:web","capacity":{{"ssh":{{"host":"203.0.113.7"}}}}}},{{"id":"machine:box","capacity":{{"ssh":{{"host":"203.0.113.8"}}}}}}],
            "networks":[
                {{"name":"office","blocks":["10.20.0.0/16"],"subnets":[
                    {{"cidr":"10.20.1.0/24","machines":["machine:web"]}},{{"cidr":"10.20.2.0/24","machines":["machine:box"]}}
                ]}},
                {{"name":"service","blocks":["10.21.0.0/16"],"subnets":[
                    {{"cidr":"10.21.3.0/24","machines":["machine:web"]}},{{"cidr":"10.21.4.0/24","machines":["machine:box"]}}
                ]}}
            ],
            "instances":[{{"part":"postgres","id":"instance:main"}}],
            "containers":[{{"id":"container:search","image":"busybox@sha256:{}","port":8080}},{{"id":"container:index","image":"ghcr.io/bsamiee/index:2"}}],
            "routes":[{{"target":"container:search","subdomain":"search"}},{{"target":{{"app":"app:portfolio","process":"web"}},"subdomain":"api","path":"/v1"}}],
            "daemons":[{{"id":"daemon:sync","command":["sync"]}}],
            "place":[{{"thing":{{"app":"app:portfolio","process":"web"}},"on":["machine:web","machine:box"],"replicas":3}},{{"thing":{{"app":"app:portfolio","process":"work"}},"on":"machine:box"}},
                     {{"thing":"instance:main","on":"machine:box"}},{{"thing":"container:search","on":"machine:box"}},{{"thing":"container:index","on":"machine:web"}},
                     {{"thing":"daemon:sync","on":"machine:web"}}]}}]}}"#,
        "8".repeat(64),
    ))?;
    let environment = document.environment(&literal!(Name, "production")).ok_or(Failure::Missing("production"))?;
    let candidates = placed(&document, environment).map_err(Failure::Refused)?;
    let (web, box_host) = (literal!(Name, "web"), literal!(Name, "box"));
    let available = Limits { available: true, disk_bytes: Some(128 << 30), ..Limits::default() };
    let evidence = Evidence {
        machines: BTreeMap::from([
            (web.clone(), Limits { cpus: Some(2), memory_bytes: Some(512 << 20), gpus: Some(0), ..available.clone() }),
            (box_host.clone(), Limits { cpus: Some(4), memory_bytes: Some(1 << 30), gpus: Some(1), ..available }),
        ]),
        addresses: BTreeMap::from([
            (web.clone(), BTreeSet::from([Ipv4Addr::new(10, 20, 1, 7).into(), Ipv4Addr::new(10, 21, 3, 9).into()])),
            (box_host.clone(), BTreeSet::from([Ipv4Addr::new(10, 20, 2, 8).into(), Ipv4Addr::new(10, 21, 4, 10).into()])),
        ]),
        ..Evidence::default()
    };
    let placement = candidates.schedule(&document, environment, evidence.clone())?.solve(microlp::SolveOptions::default())?;
    let (busybox, index) = (format!("docker.io/library/busybox@sha256:{}", "8".repeat(64)), "ghcr.io/bsamiee/index:2");
    let images = vec![signed(index, "ghcr.io", &format!("sha256:{}", "9".repeat(64)))?, PinnedImage::parse(&busybox)?];
    let plan = Plan::named(&document, environment, &placement, &images, Inventory::default());
    let text = plan.to_string();
    let rendered = serde_json::to_value(&plan)?;
    for output in [&text, &rendered.to_string()] {
        assert!(!["registry-reader", "pull-only-fixture", "base banner", "environment banner"].into_iter().any(|value| output.contains(value)), "{output}");
    }
    let main = plan.instances.iter().find(|service| service.name.as_ref() == "main").ok_or(Failure::Missing("the declared PostgreSQL instance"))?;
    assert_fields(
        &serde_json::to_value(main)?,
        &[
            ("/id", json!("instance:main")),
            ("/on", json!("box")),
            ("/ready/6432/exec/0", json!("psql")),
            ("/shares/0/extensions", json!([{"name":"vector","version":"0.8.7"}])),
            ("/shares/0/settings", json!({"statement_timeout":"2s","jit":false})),
        ],
    );
    assert_fields(
        &rendered,
        &[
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
            (
                "/privatePaths",
                json!({"machine:web":{"machine:box":[
                    {"network":"office","source":"10.20.1.0/24","destination":"10.20.2.0/24","observed":"10.20.2.8"},
                    {"network":"service","source":"10.21.3.0/24","destination":"10.21.4.0/24","observed":"10.21.4.10"}
                ]}}),
            ),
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
    unobserved_gpu.machines.get_mut(&box_host).ok_or(Failure::Missing("the GPU host evidence"))?.gpus = None;
    let task = Workload::Process(ProcessReference { app: "app:portfolio".parse()?, process: literal!(Name, "work") });
    assert_conflicts(
        &candidates.schedule(&document, environment, unobserved_gpu)?.solve(microlp::SolveOptions::default()),
        &[PlacementConflict::Capacity { machine: box_host.clone(), resource: Resource::Gpu, required: 1, observed: None }, PlacementConflict::Count { workload: task, copies: 1, assigned: 0 }],
    );

    let mut changed = evidence;
    changed.addresses.insert(box_host.clone(), BTreeSet::from([Ipv4Addr::new(10, 21, 4, 27).into()]));
    placement.admit(&document, environment, &changed).1?;

    changed.machines.get_mut(&web).ok_or(Failure::Missing("the public host evidence"))?.cpus = Some(1);
    changed.addresses.insert(box_host, BTreeSet::from([Ipv4Addr::new(192, 0, 2, 8).into()]));
    let server = Workload::Process(ProcessReference { app: "app:portfolio".parse()?, process: web.clone() });
    assert_conflicts(
        &placement.admit(&document, environment, &changed).1,
        &[
            PlacementConflict::Capacity { machine: web.clone(), resource: Resource::Cpu, required: 2, observed: Some(1) },
            PlacementConflict::Unreachable { workload: server, machine: web, dependency: Workload::Instance(literal!(Name, "main")) },
        ],
    );
    Ok(())
}
