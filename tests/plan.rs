use core::error::Error;
use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use bollard_stubs::models::{ContainerCreateBody, ContainerUpdateBody, NetworkCreateRequest, VolumeCreateRequest};
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::errors::{InvalidValue, Refusal, Site, Subject};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::DocumentError;
use zirbana::reference::{Address, Segment};
use zirbana_deployment::accounts::credentials::{Secret, TAILSCALE};
use zirbana_deployment::accounts::requirements::unheld;
use zirbana_deployment::development::guest::Needed;
use zirbana_deployment::host::SYSTEM;
use zirbana_deployment::host::paths::EngineHome;
use zirbana_deployment::inventory::Inventory;
use zirbana_deployment::machines::bootstrap::{Installation, timer};
use zirbana_deployment::machines::daemons::{manager, service};
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_deployment::report::Plan;
use zirbana_deployment::report::local::{Effect, guest, installed, stated, supervised};
use zirbana_deployment::{DeploymentError, Recovery};
use zirbana_docker::containers::comparison::Difference;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Resource, Step};
use zirbana_docker::projects::replacement::Member;
use zirbana_docker::{ContainerSpec, Project};
use zirbana_machine::Machine;
use zirbana_machine::files::Entry;
use zirbana_placement::PlanError;
use zirbana_placement::placement::placed;
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement::scheduling::{Evidence, Limits};
use zirbana_placement::services::NativeNames;
use zirbana_project_tests::decode;
use zirbana_provisioning::graph::{Graph, Interruption, Reason};
use zirbana_registry::credentials::HostCredential;
use zirbana_registry::{Credential, PinnedImage};
use zirbana_service_manager::{ActiveState, FileKind, Manager, ProcessState, ServiceError, ServiceId, ServiceManager, ServiceStatus};
use zirbana_state::StateFailure;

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
    Value(#[from] InvalidValue),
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
    let credential = Credential::Password("registry-reader".to_owned(), "pull-only-fixture".into());
    Ok(PinnedImage::new(&reference.parse()?, digest.parse()?, Some(HostCredential { host: host.parse()?, credential })))
}

#[track_caller]
fn assert_fields<const N: usize>(report: &Value, expected: &[(&str, Value); N]) {
    assert_eq!(expected.each_ref().map(|(path, _)| (*path, report.pointer(path))), expected.each_ref().map(|(path, value)| (*path, Some(value))), "report fields");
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
        name => Ok::<_, InvalidValue>((account.clone(), Segment::Machine(Name::try_new(name)?).into())),
    };
    let wanted = [owner("backend")?, owner("primary")?, owner("standby")?];
    let expected = missing.iter().map(|name| owner(name).map(|(_, subject)| Site::from(subject))).collect::<Result<Vec<_>, _>>()?;
    let refused = unheld(wanted, |name| held.contains(&name), false).err().into_iter().flatten().map(|refusal| refusal.at).collect::<Vec<_>>();
    assert_eq!(refused, expected, "held {held:?}");
    Ok(())
}

// --- [INSTALL]

#[rstest]
#[case::unloaded_with_matching_units(Some(false), None, false, "start")]
#[case::loaded_with_changed_service(Some(true), Some((FileKind::Service, Some("[Service]\nExecStart=/usr/bin/false\n"))), false, "restart")]
#[case::loaded_with_changed_timer(Some(true), Some((FileKind::Timer, Some("[Timer]\nOnCalendar=hourly\n"))), false, "restart")]
#[case::loaded_with_missing_service(Some(true), Some((FileKind::Service, None)), false, "restart")]
#[case::changed_engine_with_matching_loaded_timer(Some(true), None, true, "")]
#[case::offline_with_missing_service(None, Some((FileKind::Service, None)), false, "install")]
#[case::offline_with_matching_units(None, None, false, "")]
fn timer_effect_depends_on_native_state_and_both_unit_files(
    #[case] active: Option<bool>,
    #[case] edited: Option<(FileKind, Option<&'static str>)>,
    #[case] differs: bool,
    #[case] expected: &str,
) -> Result<(), Box<dyn Error>> {
    let home = EngineHome::User(Path::new("/home/dev"));
    let services = ServiceManager { manager: Manager::Systemd, ..manager(Machine::Local, Path::new("/home/dev")) };
    let timer = timer(&services, home)?;
    let desired = services.files(&timer)?;
    let held = desired.iter().filter_map(|(path, entry)| {
        let entry = match edited {
            Some((kind, replacement)) if FileKind::of(path) == Some(kind) => Entry::File(replacement?.into()),
            _ => entry.clone(),
        };
        Some((path.clone(), entry))
    });
    let status = active.map(|active| ServiceStatus { active: Some(if active { ActiveState::Active } else { ActiveState::Inactive }), enabled: Some(active), ..ServiceStatus::default() });
    let observed = zirbana_service_manager::Observation {
        files: held.collect(),
        services: status.map(|status| (timer.id.clone(), status)).into_iter().collect(),
        offline: active.is_none().then_some(timer.id.scope).into_iter().collect(),
        ..zirbana_service_manager::Observation::default()
    };
    let planned = services.plan(&timer.id.name, core::slice::from_ref(&timer), &observed).map_err(Failure::Daemons)?;
    let action = planned.stages().flatten().map(|change| change.action.clone()).collect::<Vec<_>>();
    let install = Installation { version: env!("CARGO_PKG_VERSION").to_owned(), scope: zirbana::daemon::Scope::User, differs, timer: planned };
    let wanted = match expected {
        "start" => zirbana_service_manager::plan::Action::Start(desired),
        "restart" => zirbana_service_manager::plan::Action::Restart(desired),
        "install" => zirbana_service_manager::plan::Action::Install(desired),
        _ => zirbana_service_manager::plan::Action::Unchanged,
    };
    assert_eq!(action, [wanted], "active {active:?} with unit edits {edited:?}");

    let effects = installed(&install);
    let reported = effects.iter().map(|effect| (effect.subject.starts_with("engine "), effect.action)).collect::<Vec<_>>();
    let stated = [(true, "install")].into_iter().filter(|_| differs).chain([(false, expected)].into_iter().filter(|(_, action)| !action.is_empty()));
    assert_eq!(reported, stated.collect::<Vec<_>>(), "the engine copy and timer have separate states");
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
    let resources = resolved(&document, Os::Linux, &NativeNames::default()).map_err(Failure::Refused)?;
    let change = |name: &str, scope, action| {
        zirbana_service_manager::plan::Plan::from(zirbana_service_manager::plan::Change { service: ServiceId::new(name.to_owned(), scope), action, upload: None, readiness: None })
    };
    let member = "sha256:5dc9978190a960d97093daa31428391acc282501de334a24f7b73d58063d901e";
    let member_ref = format!("ghcr.io/bsamiee/zirbana-postgres:19@{member}");
    let member_image = PinnedImage::parse(&member_ref)?;
    let wanted = |name: &str| ContainerSpec {
        project: Project::new(NAMESPACE, "tools.local"),
        name: name.to_owned(),
        identity: name.to_owned(),
        image: member_image.clone(),
        body: ContainerCreateBody::default(),
        ..
    };
    let app = "sha256:9a8b7c6d5e4f30211f2e3d4c5b6a79880f1e2d3c4b5a69788796a5b4c3d2e1f0";
    let created = |name: &str| Member { spec: wanted(name), .. };
    let replaced = Member { spec: wanted("zirbana.tools.local.cache"), predecessor: Some("cache".to_owned()), reasons: vec![Difference::IMAGE] };
    let changes = vec![
        Change::Pull(member_image.clone()),
        Change::Pull(signed("ghcr.io/bsamiee/app:1", "ghcr.io", app)?),
        Change::CreateNetwork(Box::new(NetworkCreateRequest { name: "zirbana.tools.local".to_owned(), ..NetworkCreateRequest::default() })),
        Change::CreateVolume(Box::new(VolumeCreateRequest { name: Some("zirbana.tools.local.postgres".to_owned()), ..VolumeCreateRequest::default() })),
        Change::Remove { resource: Resource::Container("zirbana.tools.local.old".to_owned()), id: "old".to_owned() },
        Change::Install(nev![created("zirbana.tools.local.postgres")]),
        Change::Install(nev![replaced]),
        Change::Keep { id: "queue".to_owned(), spec: Box::new(wanted("zirbana.tools.local.queue")), update: Some(Box::<ContainerUpdateBody>::default()), run: None },
        Change::Keep { id: "mail".to_owned(), spec: Box::new(wanted("zirbana.tools.local.mail")), update: None, run: None },
        Change::Install(nev![created("zirbana.tools.local.postgres-pgbouncer")]),
        Change::Remove { resource: Resource::Network("zirbana.tools.other".to_owned()), id: "other-network".to_owned() },
    ];
    let containers = zirbana_docker::projects::plan::Plan { steps: changes.into_iter().map(|made| Step { change: made, .. }).collect() };
    let home = Path::new("/home/dev");
    let prefix = "zirbana.tools.local.";
    let exporter = resources.daemons.iter().find(|daemon| daemon.id.name().as_ref() == "exporter").ok_or(Failure::Missing("the exporter daemon"))?;
    let running = || ServiceStatus { process: ProcessState::Running { pid: core::num::NonZero::<u32>::MIN }, ..ServiceStatus::default() };
    let (user, system) = (zirbana_service_manager::supervision::Scope::User, zirbana_service_manager::supervision::Scope::System);
    let services = ServiceManager { manager: Manager::Systemd, ..manager(Machine::Local, home) };
    let observed = zirbana_service_manager::Observation {
        files: services.files(&service(prefix, exporter, home, home))?,
        services: BTreeMap::from([
            (ServiceId::new(format!("{prefix}sync"), system), running()),
            (ServiceId::new(format!("{prefix}relay"), user), running()),
            (ServiceId::new(format!("{prefix}exporter"), user), running()),
        ]),
        offline: BTreeSet::from([system]),
        ..zirbana_service_manager::Observation::default()
    };
    let requested = resources.daemons.iter().map(|daemon| service(prefix, daemon, home, home)).collect::<Vec<_>>();
    let daemons = services.plan(prefix, &requested, &observed).map_err(Failure::Daemons)?;
    let install = [
        Installation {
            version: "1.4.2".to_owned(),
            scope: zirbana::daemon::Scope::User,
            differs: true,
            timer: change("zirbana.prune", user, zirbana_service_manager::plan::Action::Restart(BTreeMap::new())),
        },
        Installation {
            version: "2.1.0".to_owned(),
            scope: zirbana::daemon::Scope::System,
            differs: false,
            timer: change("zirbana.prune.system", system, zirbana_service_manager::plan::Action::Start(BTreeMap::new())),
        },
    ];
    let edit = zirbana_lima::Change::Edit { running: true, settings: serde_json::Map::from_iter([("param".to_owned(), json!({"release": "29.10.1"}))]) };
    let prepared = guest(&Needed { needs_tools: false, change: Some(edit) }, &["zirbana.tools.local.cache", "builder"].map(str::to_owned));
    let here = |part: Option<Segment>| part.into_iter().fold(Segment::Machine(literal!(Name, "local")).into(), |machine: Address, part| machine.child(part));
    let [engine_here, runtime, containers_here, daemons_here] = [None, Some(Segment::Runtime), Some(Segment::Services), Some(Segment::Daemons)].map(here);
    let effects = BTreeMap::<_, Vec<_>>::from([
        (engine_here.clone(), install.iter().flat_map(installed).collect()),
        (runtime.clone(), prepared),
        (containers_here.clone(), containers.steps.iter().filter_map(|step| Effect::of(&step.change)).collect()),
        (daemons_here.clone(), supervised("daemon", &daemons).map(|(_, effect)| effect).collect()),
    ]);
    let updated = |address: &Address, needs: Option<&Address>| {
        let check = zirbana_provisioning::graph::Change {
            address: address.clone(),
            action: zirbana_provisioning::graph::Action::Check,
            reason: Reason::Standing,
            work: Value::Null,
            dependencies: needs.into_iter().cloned().collect(),
            ..
        };
        stated(check, effects.get(address).map_or(&[][..], Vec::as_slice))
    };
    let ordered = [updated(&engine_here, None), updated(&daemons_here, Some(&engine_here)), updated(&runtime, Some(&daemons_here)), updated(&containers_here, Some(&runtime))];
    let plan = Plan::local(&document, &resources, Graph::new(ordered, [])?, None)?;
    let (text, report) = (plan.to_string(), serde_json::to_value(&plan)?);
    let rows = report.to_string();
    let exposed = [&text, &rows].iter().any(|printed| printed.contains("registry-reader") || printed.contains("pull-only-fixture"));
    assert!(!exposed, "the pull reports its registry without exposing its credentials: {text}{rows}");
    let restarted = [("restart", ["guest zirbana", "container `zirbana.tools.local.cache`", "container `builder`"].as_slice())];
    let engine = [("install", ["engine 1.4.2 user"].as_slice()), ("restart", &["timer zirbana.prune"]), ("start", &["timer zirbana.prune.system"])];
    let (pulled, signed_app) = (format!("image {member_ref}"), format!("image ghcr.io/bsamiee/app:1@{app} with the credential of ghcr.io"));
    let docker = [
        (
            "create",
            ["network `zirbana.tools.local`", "volume `zirbana.tools.local.postgres`", "container `zirbana.tools.local.postgres`", "container `zirbana.tools.local.postgres-pgbouncer`"].as_slice(),
        ),
        ("pull", &[pulled.as_str(), signed_app.as_str()]),
        ("recreate", &["container `zirbana.tools.local.cache`"]),
        ("remove", &["container `zirbana.tools.local.old`", "network `zirbana.tools.other`"]),
        ("update", &["container `zirbana.tools.local.queue`"]),
    ];
    let daemons = [
        ("install", ["daemon zirbana.tools.local.backfill"].as_slice()),
        ("remove", &["daemon zirbana.tools.local.sync"]),
        ("restart", &["daemon zirbana.tools.local.relay"]),
        ("start", &["daemon zirbana.tools.local.sync"]),
    ];
    let expected = [
        ("machine:local", "it was requested", engine.as_slice()),
        ("machine:local/daemons", "it was requested", &daemons),
        ("machine:local/runtime", "the declaration changed param", &restarted),
        ("machine:local/services", "it was requested", &docker),
    ];
    let reported = report.get("changes").and_then(Value::as_array).into_iter().flatten().map(|held| json!([held.get("address"), held.get("work")])).collect::<Vec<_>>();
    assert_eq!(
        reported,
        expected.iter().map(|(address, _, work)| json!([address, work.iter().copied().collect::<BTreeMap<_, _>>()])).collect::<Vec<_>>(),
        "structured native work of each change, in the order apply takes"
    );
    let printed = text.lines().skip_while(|line| *line != "Changes").skip(1).take_while(|line| !line.starts_with("Up selects"));
    let lines =
        expected.iter().flat_map(|(address, reason, work)| core::iter::once(format!("update {address}, as {reason}")).chain(work.iter().map(|(action, held)| format!("  {action}: {}", json!(held)))));
    let is_work = |line: &&str| !["  interruption:", "  after:", "total cost:"].iter().any(|other| line.starts_with(other));
    assert_eq!(printed.filter(is_work).collect::<Vec<_>>(), lines.collect::<Vec<_>>(), "printed native work for the engine, supervised jobs, guest and Docker");
    Ok(())
}

#[test]
fn starting_a_stopped_guest_interrupts_nothing_and_says_that_it_is_stopped() {
    let runtime =
        || zirbana_provisioning::graph::Change { address: "machine:local/runtime".to_owned(), action: zirbana_provisioning::graph::Action::Check, reason: Reason::Standing, work: Value::Null, .. };
    let edit = |running| zirbana_lima::Change::Edit { running, settings: serde_json::Map::from_iter([("cpus".to_owned(), json!(4))]) };
    let declared = Reason::Declared(BTreeSet::from(["cpus".to_owned()]));
    let cases = [
        (zirbana_lima::Change::Create, Reason::Missing, Interruption::None),
        (zirbana_lima::Change::Start, Reason::Stopped, Interruption::None),
        (edit(false), declared.clone(), Interruption::None),
        (edit(true), declared, Interruption::Service),
    ];
    for (change, reason, interruption) in cases {
        let effects = guest(&Needed { needs_tools: false, change: Some(change) }, &[]);
        let planned = stated(runtime(), &effects);
        assert_eq!((planned.reason, planned.interruption), (reason, interruption), "{effects:?}");
    }
}

#[test]
fn local_plan_whose_docker_does_not_answer_plans_its_containers_once_it_does() -> Result<(), Failure> {
    let document = decode(
        r#"{"schema":"<version>","backend":"tools","apps":[
        {"id":"app:web","source":{"node":{"path":"./web"}},
         "resources":{"db":{"postgres":{}},"messages":{"queue":{"name":"inbox"}}},"settings":{"private":{"secret":{}},"banner":"value withheld"},
         "processes":{"web":{"port":4000,"keep":{"ready":{"http":"/ready"}}}}},
        {"id":"app:jobs","source":{"python":{"path":"./jobs"}},"resources":{"db":{"postgres":{}},"messages":{"receive":{"queue":{"name":"inbox"}}}}}
    ]}"#,
    )?;
    let resources = resolved(&document, SYSTEM, &NativeNames::default()).map_err(Failure::Refused)?;
    let nothing = || Graph::new([], []).map_err(|_| Failure::Missing("an empty graph"));
    let plan = Plan::local(&document, &resources, nothing()?, None)?;
    let rows = serde_json::to_value(&plan)?;
    assert_fields(
        &rows,
        &[
            ("/observed", Value::Null),
            ("/changes", json!([])),
            ("/exec/web", json!(["main-app-jobs-db", "main-app-web-db"])),
            ("/applications/web/resources/db/instance", json!("main-app-web-db")),
            ("/applications/web/resources/messages/role", json!("sender")),
            ("/applications/jobs/resources/messages/role", json!("receiver")),
            ("/applications/web/settings/ZIRBANA_PRIVATE/input", json!("ZIRBANA_APP_WEB__PRIVATE")),
            ("/applications/web/processes/web/keep/ready/http", json!(":4000/ready")),
            ("/applications/jobs/processes/web/unavailable", json!("`app:jobs/process:web` needs an `entry`")),
        ],
    );
    let home = rows.pointer("/instances/main-app-jobs-db").ok_or(Failure::Missing("the receiver's database"))?;
    let forwarding = rows.pointer("/instances/main-app-web-db").ok_or(Failure::Missing("the sender's database"))?;
    assert_fields(
        home,
        &[
            ("/shares/0/owner", json!("app:jobs/database:db")),
            ("/shares/0/queues", json!([{"name":"queue:inbox","native":"inbox","stored":{"retention":"168h","partition":null,"size":null,"senders":{}}}])),
        ],
    );
    assert_fields(
        forwarding,
        &[
            ("/shares/0/owner", json!("app:web/database:db")),
            ("/shares/0/queues", json!([{"name":"queue:inbox","native":"inbox","forwarded":"app:jobs"}])),
            ("/roles/web_db/mover", json!(["web_db_mover"])),
        ],
    );
    let text = plan.to_string();
    assert!(text.contains("Up selects [jobs, web]") && text.contains("are planned once it does") && text.contains("main-app-web-db:5432"));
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
    let answer = Plan::local(&document, &resources, nothing()?, Some(&observed))?;
    let answer_text = answer.to_string();
    let observed_lines = answer_text.lines().skip_while(|line| *line != "Observed Docker containers").skip(1).take_while(|line| *line != "Desired topology");
    assert_eq!(observed_lines.collect::<Vec<_>>(), ["  previous-task exited, exit 17", "  web.web running, health healthy", "    4000/tcp at 127.0.0.1:42001, [::1]:42002"]);
    assert_fields(
        &serde_json::to_value(answer)?,
        &[(
            "/observed",
            json!({
                "web.web":{"status":"running","health":"healthy","exitCode":null,"ports":{"4000/tcp":["127.0.0.1:42001","[::1]:42002"]}},
                "previous-task":{"status":"exited","health":null,"exitCode":17,"ports":{}}
            }),
        )],
    );
    Ok(())
}

// --- [PLACED]

#[test]
fn named_plan_reports_only_placements_supported_by_capacity_and_private_paths() -> Result<(), Box<dyn Error>> {
    let document = decode(&format!(
        r#"{{"schema":"<version>","backend":"studio","hosted":[{{"doppler.project":{{}}}},{{"cloudflare.objectStorage":{{}}}}],
        "apps":[{{"id":"app:portfolio","source":{{"node":{{"path":"./apps/portfolio"}}}},
            "resources":{{"db":{{"postgres":{{"extensions":[{{"name":"vector","version":"0.8.7"}}],"settings":{{"statement_timeout":"2s","jit":false}}}}}},"files":{{"bucket":{{}}}}}},
            "settings":{{"banner":"base banner"}},
            "processes":{{"web":{{"port":3000,"memory":"512MiB","cpus":2}},"work":{{"entry":["node","dist/work.js","--queue","mail jobs"],"run":"release","gpus":1}}}}}}],
        "environments":[{{"id":"environment:production","label":"prod","zone":{{"cloudflare.zone":{{"id":"zone:example.com"}}}},"hosted":[{{"cloudflare.objectStorage":{{}}}}],
            "overrides":[{{"app":"app:portfolio","settings":{{"banner":"environment banner"}}}}],
            "machines":[{{"id":"machine:web","capacity":{{"ssh":{{"host":"203.0.113.7"}}}}}},{{"id":"machine:box","capacity":{{"ssh":{{"host":"203.0.113.8"}}}}}}],
            "networks":[
                {{"id":"network:office","blocks":["10.20.0.0/16"],"subnets":[
                    {{"cidr":"10.20.1.0/24","machines":["machine:web"]}},{{"cidr":"10.20.2.0/24","machines":["machine:box"]}}
                ]}},
                {{"id":"network:service","blocks":["10.21.0.0/16"],"subnets":[
                    {{"cidr":"10.21.3.0/24","machines":["machine:web"]}},{{"cidr":"10.21.4.0/24","machines":["machine:box"]}}
                ]}}
            ],
            "instances":[{{"service":"postgres","id":"instance:main"}}],
            "containers":[{{"id":"container:search","image":"busybox@sha256:{}","port":8080}},{{"id":"container:index","image":"ghcr.io/bsamiee/index:2"}}],
            "routes":[{{"target":"container:search","subdomain":"search"}},{{"target":"app:portfolio/process:web","subdomain":"api","path":"/v1"}}],
            "daemons":[{{"id":"daemon:sync","command":["sync"]}}],
            "place":[{{"workload":"app:portfolio/process:web","on":["machine:web","machine:box"],"replicas":3}},
                     {{"workload":"app:portfolio/process:work","on":"machine:box"}},
                     {{"workload":"instance:main","on":"machine:box"}},{{"workload":"container:search","on":"machine:box"}},{{"workload":"container:index","on":"machine:web"}},
                     {{"workload":"daemon:sync","on":"machine:web"}}]}}]}}"#,
        "8".repeat(64),
    ))?;
    let environment = document.environment(&literal!(Name, "production")).ok_or(Failure::Missing("production"))?;
    let candidates = placed(&document, environment, &NativeNames::default()).map_err(Failure::Refused)?;
    let (web, box_host) = (literal!(Name, "web"), literal!(Name, "box"));
    let available = Limits { available: true, disk_bytes: Some(128 << 30), ..Limits::default() };
    let evidence = Evidence {
        machines: BTreeMap::from([
            (web.clone(), Limits { cpus: Some(2), memory_bytes: Some(512 << 20), gpus: Some(0), ..available.clone() }),
            (box_host.clone(), Limits { cpus: Some(4), memory_bytes: Some(1 << 30), gpus: Some(1), ..available }),
        ]),
        addresses: BTreeMap::from([
            (web, BTreeSet::from([Ipv4Addr::new(10, 20, 1, 7).into(), Ipv4Addr::new(10, 21, 3, 9).into()])),
            (box_host, BTreeSet::from([Ipv4Addr::new(10, 20, 2, 8).into(), Ipv4Addr::new(10, 21, 4, 10).into()])),
        ]),
        ..Evidence::default()
    };
    let placement = candidates.schedule(&document, environment, zirbana_placement::selection::Change::default(), evidence).solve(microlp::SolveOptions::default())?;
    let (busybox, index) = (format!("docker.io/library/busybox@sha256:{}", "8".repeat(64)), "ghcr.io/bsamiee/index:2");
    let images = vec![signed(index, "ghcr.io", &format!("sha256:{}", "9".repeat(64)))?, PinnedImage::parse(&busybox)?];
    let plan = Plan::named(&document, environment, &placement, &images, Inventory::default());
    let text = plan.to_string();
    let rendered = serde_json::to_value(&plan)?;
    for output in [&text, &rendered.to_string()] {
        assert!(!["registry-reader", "pull-only-fixture", "base banner", "environment banner"].into_iter().any(|value| output.contains(value)), "{output}");
    }
    let held = StateFailure::Changed { environment: "production".to_owned(), address: "app:portfolio".to_owned() };
    let mut unread = Inventory::default();
    unread.failures.push(DeploymentError::from(held).at(&environment.id));
    let partial = DeploymentError::PartialPlan(Box::new(Plan::named(&document, environment, &placement, &images, unread)));
    assert_eq!(partial.recovery(), Some((Recovery::Replan, Some("production"))), "a failed observation keeps the recovery its error advises");
    assert_eq!(DeploymentError::IncompleteBackup.at(&environment.id).recovery(), Some((Recovery::VerifyBackup, Some("production"))), "an environment names itself where its error does not");
    let main = plan.instances.get("main").ok_or(Failure::Missing("the declared PostgreSQL instance"))?;
    assert_fields(
        &serde_json::to_value(main)?,
        &[
            ("/declared", json!("instance:main")),
            ("/placed/machine/on", json!("machine:box")),
            ("/ready/6432/exec/0", json!("psql")),
            ("/shares/0/extensions", json!([{"name":"vector","version":"0.8.7"}])),
            ("/shares/0/settings", json!({"statement_timeout":"2s","jit":false})),
        ],
    );
    assert_fields(
        &rendered,
        &[
            ("/scope", json!("named")),
            ("/applications/portfolio/resources/db/instance", json!("main")),
            ("/applications/portfolio/resources/db/owner", json!("app:portfolio/database:db")),
            ("/applications/portfolio/settings/ZIRBANA_BANNER", json!("environment")),
            ("/applications/portfolio/processes/web/on", json!({"machine:box":2,"machine:web":1})),
            ("/applications/portfolio/processes/web/port", json!(3000)),
            ("/applications/portfolio/processes/web/unavailable", Value::Null),
            ("/applications/portfolio/processes/work/on", json!({"machine:box":1})),
            ("/applications/portfolio/processes/work/gpus", json!(1)),
            ("/applications/portfolio/processes/work/run", json!("release")),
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
                    {"address":{"zone":"zone:example.com","subdomain":"prod-search","fqdn":"prod-search.example.com"},"target":"container:search","subdomain":"search",
                     "visibility":"public"},
                    {"address":{"zone":"zone:example.com","subdomain":"prod-api","fqdn":"prod-api.example.com"},"target":"app:portfolio/process:web","subdomain":"api","path":"/v1",
                     "visibility":"public"},
                    {"address":{"zone":"zone:example.com","subdomain":"prod","fqdn":"prod.example.com"},"target":"app:portfolio/process:web",
                     "visibility":"public"},
                ]),
            ),
            ("/images", json!([busybox, format!("{index}@sha256:{} with the credential of ghcr.io", "9".repeat(64))])),
            ("/daemons/0/on", json!("machine:web")),
        ],
    );
    assert_eq!(
        plan.containers.iter().map(|container| (container.id.name().as_ref(), container.on.as_ref().map(|on| on.name().as_ref()))).collect::<BTreeMap<_, _>>(),
        BTreeMap::from([("index", Some("web")), ("search", Some("box")),])
    );
    assert!(
        text.contains("once per release on box (1)")
            && text.contains("continuously on box (2), web (1)")
            && text.contains("extensions vector 0.8.7")
            && text.contains("public route prod-api.example.com/v1 to `app:portfolio/process:web`"),
        "{text}"
    );
    Ok(())
}
