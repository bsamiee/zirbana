use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bollard_stubs::models::{ContainerCreateBody, ContainerUpdateBody, NetworkCreateRequest, VolumeCreateRequest};
use nonempty_collections::{NEVec, nev};
use oci_spec::OciSpecError;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_deployment::{Local, Plan};
use zirbana_docker::{Guest, Steps, Wanted};
use zirbana_document::{DocumentError, Refusal, Registry, Scope, Secret, Subject, literal};
use zirbana_image::{AuthConfig, AuthConfigError, Image, ImageSource, RegistryAuth};
use zirbana_plan::{EngineHome, placed, unheld};
use zirbana_supervisor::{Act, Change, File, Install, Kind, State, housekeeping, installed};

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

// --- [SECRETS]

#[rstest]
#[case::first_set_held_whole(&["API_KEY", "ROOT_KEY"], vec![])]
#[case::second_set_held_whole(&["CLIENT_ID", "CLIENT_SECRET", "ROOT_KEY"], vec![])]
#[case::half_of_a_set(&["CLIENT_SECRET", "ROOT_KEY"], vec![Secret::Credential(&[&["API_KEY"], &["CLIENT_ID", "CLIENT_SECRET"]])])]
#[case::names_that_are_no_set_s_variables(&["API", "CLIENT", "ROOT_KEY"], vec![Secret::Credential(&[&["API_KEY"], &["CLIENT_ID", "CLIENT_SECRET"]])])]
#[case::each_unheld_secret_refused(&[], vec![Secret::Named(literal!(VariableName, "ROOT_KEY")), Secret::Credential(&[&["API_KEY"], &["CLIENT_ID", "CLIENT_SECRET"]])])]
fn credential_is_held_where_every_variable_of_one_of_its_sets_is(#[case] held: &[&str], #[case] refused: Vec<Secret>) {
    let wanted = BTreeMap::from([(Secret::Credential(&[&["API_KEY"], &["CLIENT_ID", "CLIENT_SECRET"]]), Subject::Backend), (Secret::Named(literal!(VariableName, "ROOT_KEY")), Subject::Backend)]);
    let want = refused.into_iter().map(|secret| Refusal::Unresolved { subject: Subject::Backend, names: Subject::Secret(secret), within: Box::new(Subject::Local) }).collect();
    assert_eq!(unheld(wanted, |name| held.contains(&name), &Subject::Local), NEVec::try_from_vec(want).map_or(Ok(()), Err), "held {held:?}");
}

// --- [INSTALL]

#[rstest]
#[case::unloaded_with_its_files_written(&[("zirbana.tend.service", "[Service]\n"), ("zirbana.tend.timer", "[Timer]\n")], Some(State::Unloaded), Some(Act::Load as fn(_) -> _))]
#[case::loaded_with_a_file_of_other_bytes(&[("zirbana.tend.service", "[Service]\n"), ("zirbana.tend.timer", "[Timer]\nOnCalendar=hourly\n")], Some(State::Loaded), Some(reloaded as fn(_) -> _))]
#[case::loaded_with_a_file_absent(&[("zirbana.tend.timer", "[Timer]\n")], Some(State::Loaded), Some(reloaded as fn(_) -> _))]
#[case::loaded_with_its_files_written(&[("zirbana.tend.service", "[Service]\n"), ("zirbana.tend.timer", "[Timer]\n")], Some(State::Loaded), None)]
#[case::no_supervisor_and_no_files(&[], None, Some(Act::Write as fn(_) -> _))]
#[case::no_supervisor_and_its_files_written(&[("zirbana.tend.service", "[Service]\n"), ("zirbana.tend.timer", "[Timer]\n")], None, None)]
fn timer_is_loaded_where_unloaded_and_rewritten_where_a_file_differs(#[case] held: &[(&str, &str)], #[case] state: Option<State>, #[case] act: Option<fn(BTreeMap<PathBuf, File>) -> Act>) {
    let (home, folder) = (Path::new("/home/dev"), PathBuf::from("/home/dev/.config/systemd/user"));
    let files = |pairs: &[(&str, &str)]| pairs.iter().map(|(name, text)| (folder.join(name), text.as_bytes().to_vec())).collect::<BTreeMap<_, _>>();
    let written = BTreeMap::from([
        (folder.join("zirbana.tend.service"), File { kind: Kind::Service, bytes: b"[Service]\n".to_vec() }),
        (folder.join("zirbana.tend.timer"), File { kind: Kind::Timer, bytes: b"[Timer]\n".to_vec() }),
    ]);
    let want = act.map_or(Act::Unchanged, |made| made(written.clone()));
    let install = installed(EngineHome::User(home), true, written, &files(held), state);
    let timer = Change { name: housekeeping(EngineHome::User(home)), scope: Scope::User, act: want, upload: None, ready: None };
    assert_eq!(install, Install { version: env!("CARGO_PKG_VERSION").to_owned(), differs: true, timer }, "held {held:?}, state {state:?}");
}

const fn reloaded(files: BTreeMap<PathBuf, File>) -> Act { Act::Reload(files) }

// --- [LOCAL]

#[rstest]
#[case::never_made(Guest::Make, "start")]
#[case::stopped(Guest::Made { running: false, edits: None }, "start")]
#[case::running(Guest::Made { running: true, edits: None }, "unchanged")]
#[case::stopped_at_another_size(Guest::Made { running: false, edits: Some(nev![".memory = \"2147483648\"".to_owned()]) }, "edit and start")]
fn guest_line_names_what_the_guest_needs_first(#[case] guest: Guest, #[case] act: &str) -> Result<(), Failure> {
    let document = decode(r#"{"schema":"<version>","backend":"tools"}"#)?;
    let resources = zirbana_plan::resolved(&document, zirbana_document::SYSTEM).map_err(Failure::Refused)?;
    let local = Local { guest: Some(guest), ..Local::default() };
    let plan = Plan::local(&document, &resources, &local, None);
    assert_eq!(serde_json::to_value(&plan)?.pointer("/apply/guest").and_then(Value::as_str), Some(act));
    assert!(plan.to_string().contains(&format!("Apply\nguest: {act}\n")));
    Ok(())
}

#[test]
fn local_plan_prints_each_change_in_the_order_apply_takes() -> Result<(), Failure> {
    let document = decode(r#"{"schema":"<version>","backend":"tools"}"#)?;
    let resources = zirbana_plan::resolved(&document, zirbana_document::SYSTEM).map_err(Failure::Refused)?;
    let change = |name: &str, scope, act| Change { name: name.to_owned(), scope, act, upload: None, ready: None };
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
            zirbana_docker::Change::CreateNetwork(Box::new(NetworkCreateRequest { name: "zirbana.tools.local".to_owned(), ..NetworkCreateRequest::default() })),
            zirbana_docker::Change::CreateVolume { name: "zirbana.tools.local.postgres".to_owned(), body: Box::<VolumeCreateRequest>::default() },
            zirbana_docker::Change::Remove { name: "zirbana.tools.local.old".to_owned(), id: "old".to_owned() },
        ],
        waves: vec![
            vec![
                zirbana_docker::Change::Create(Box::new(wanted("zirbana.tools.local.postgres"))),
                zirbana_docker::Change::Recreate { id: "cache".to_owned(), wanted: Box::new(wanted("zirbana.tools.local.cache")) },
                zirbana_docker::Change::Update { name: "zirbana.tools.local.queue".to_owned(), id: "queue".to_owned(), body: Box::<ContainerUpdateBody>::default() },
                zirbana_docker::Change::Unchanged { name: "zirbana.tools.local.mail".to_owned() },
            ],
            vec![zirbana_docker::Change::Create(Box::new(wanted("zirbana.tools.local.postgres-pgbouncer")))],
        ],
        cleared: vec![zirbana_docker::Change::RemoveNetwork { name: "zirbana.tools.other".to_owned(), id: "other-network".to_owned() }],
        ..Steps::default()
    };
    let removed = BTreeSet::from([PathBuf::from("/etc/systemd/system/zirbana.tools.local.sync.service")]);
    let daemons = vec![
        vec![change("zirbana.tools.local.sync", Scope::System, Act::Remove(removed))],
        vec![
            change("zirbana.tools.local.sync", Scope::User, Act::Load(BTreeMap::new())),
            change("zirbana.tools.local.relay", Scope::User, reloaded(BTreeMap::new())),
            change("zirbana.tools.local.backfill", Scope::User, Act::Write(BTreeMap::new())),
            change("zirbana.tools.local.exporter", Scope::User, Act::Unchanged),
        ],
    ];
    let install = vec![
        Install { version: "1.4.2".to_owned(), differs: true, timer: change("zirbana.tend", Scope::User, reloaded(BTreeMap::new())) },
        Install { version: "1.4.2".to_owned(), differs: true, timer: change("zirbana.tend.system", Scope::System, Act::Load(BTreeMap::new())) },
    ];
    let guest = Guest::Made { running: true, edits: Some(nev![".param.release = \"29.10.1\"".to_owned()]) };
    let restarted = vec!["zirbana.tools.local.cache".to_owned(), "builder".to_owned()];
    let local = Local { guest: Some(guest), restarted, install, acquisitions, containers: Some(containers), daemons, services: Vec::new(), deferred_services: false };
    let plan = Plan::local(&document, &resources, &local, None);
    let (text, report) = (plan.to_string(), serde_json::to_value(&plan)?);
    let rows = report.to_string();
    let shown = [&text, &rows].iter().any(|printed| printed.contains("Aladdin") || printed.contains("open sesame"));
    assert!(!shown, "a pull signed by `ghcr.io` as `Aladdin` with `open sesame` printed {text}{rows}");
    let changes = report.pointer("/apply/containers").and_then(Value::as_array).ok_or(Failure::Plan("the ordered Docker changes"))?;
    let ordering = changes
        .iter()
        .map(|row| row.get("kind").and_then(Value::as_str).zip(row.get("change").and_then(Value::as_str)))
        .collect::<Option<Vec<_>>>()
        .ok_or(Failure::Plan("a Docker change's resource kind or action"))?;
    assert_eq!(
        ordering,
        [
            ("image", "pull"),
            ("image", "pull"),
            ("network", "create"),
            ("volume", "create"),
            ("container", "remove"),
            ("container", "create"),
            ("container", "recreate"),
            ("container", "update"),
            ("container", "unchanged"),
            ("container", "create"),
            ("network", "remove"),
        ]
    );
    assert_eq!(report.pointer("/apply/guest").and_then(Value::as_str), Some("restart"));
    assert_eq!(report.pointer("/apply/daemons/0"), Some(&json!({"kind":"daemon", "name":"zirbana.tools.local.sync", "change":"remove"})));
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
    let resources = zirbana_plan::resolved(&document, zirbana_document::SYSTEM).map_err(Failure::Refused)?;
    let daemon = Change { name: "zirbana.tools.local.sync".to_owned(), scope: Scope::User, act: Act::Load(BTreeMap::new()), upload: None, ready: None };
    let local = Local { daemons: vec![vec![daemon]], ..Local::default() };
    let plan = Plan::local(&document, &resources, &local, None);
    let rows = serde_json::to_value(&plan)?;
    let expected = [
        ("/observed", Value::Null),
        ("/apply/containers", Value::Null),
        ("/apply/daemons/0/change", json!("load")),
        ("/up", json!(["jobs", "web"])),
        ("/exec/web", json!(["main-app-jobs-db", "main-app-web-db"])),
        ("/applications/web/needs/db/instance", json!("main-app-web-db")),
        ("/applications/web/needs/messages/role", json!("sender")),
        ("/applications/jobs/needs/messages/role", json!("receiver")),
        ("/applications/web/settings/ZIRBANA_PRIVATE/input", json!("ZIRBANA_APP_WEB__PRIVATE")),
        ("/applications/web/processes/web/policy/ready/http", json!(":4000/ready")),
    ];
    assert_eq!(expected.each_ref().map(|(path, _)| (*path, rows.pointer(path))), expected.each_ref().map(|(path, value)| (*path, Some(value))));
    let instances = rows.get("instances").and_then(Value::as_array).ok_or(Failure::Plan("service instances"))?;
    let instance = |name| instances.iter().find(|instance| instance.get("name").and_then(Value::as_str) == Some(name));
    let home = instance("main-app-jobs-db").ok_or(Failure::Plan("the receiver's database"))?;
    let forwarding = instance("main-app-web-db").ok_or(Failure::Plan("the sender's database"))?;
    assert_eq!(home.pointer("/shares/0/queues"), Some(&json!([{"name":"inbox","retention":"7d".parse::<zirbana_document::Duration>()?,"senders":[]}])));
    assert_eq!(forwarding.pointer("/shares/0/queues"), Some(&json!([{"name":"inbox","receiver":"jobs"}])));
    assert_eq!(forwarding.pointer("/shares/0/roles/mover"), Some(&json!(["web_db_mover"])));
    let unavailable = rows.pointer("/applications/jobs/processes/web/unavailable").and_then(Value::as_str).ok_or(Failure::Plan("why the jobs process cannot start"))?;
    assert!(unavailable.contains("requires an explicit entry"), "{unavailable}");
    let text = plan.to_string();
    assert!(text.contains("once Docker answers") && text.contains("main-app-web-db:5432"));
    assert!(!text.contains("value withheld") && !rows.to_string().contains("value withheld"));
    Ok(())
}

// --- [PLACED]

#[test]
fn named_environment_prints_each_image_and_its_signer_where_each_thing_runs_what_each_process_needs_and_each_route() -> Result<(), Failure> {
    let document = decode(&format!(
        r#"{{"schema":"<version>","backend":"studio","forms":["doppler.project","cloudflare.r2"],
        "apps":[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},
            "needs":{{"db":{{"postgres":{{"extensions":[{{"name":"vector","version":"0.8.7"}}],"settings":{{"statement_timeout":"2s","jit":false}}}}}},"files":{{"bucket":{{}}}}}},
            "settings":{{"banner":{{"setting":"base banner"}}}},
            "processes":{{"web":{{"port":3000,"memory":"512MiB","cpus":2}},"work":{{"entry":["node","dist/work.js","--queue","mail jobs"],"once":true,"gpus":1}}}}}}],
        "environments":[{{"id":"environment:production","label":"prod","zone":{{"cloudflare.zone":{{"id":"zone:example.com"}}}},"forms":["cloudflare.r2"],
            "settings":[{{"app":"app:portfolio","values":{{"banner":"environment banner"}}}}],
            "machines":[{{"id":"machine:web","capacity":{{"ssh":{{"host":"203.0.113.7"}}}}}},{{"id":"machine:box","capacity":{{"ssh":{{"host":"203.0.113.8"}}}}}}],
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
    let mut placement = placed(&document, environment).map_err(Failure::Refused)?;
    placement.resources.instances.reverse();
    let (busybox, index) = (format!("docker.io/library/busybox@sha256:{}", "8".repeat(64)), "ghcr.io/bsamiee/index:2");
    let images = vec![
        Image { name: index.to_owned(), digest: format!("sha256:{}", "9".repeat(64)).parse()?, source: signed(index, "ghcr.io")? },
        Image { name: busybox.clone(), digest: format!("sha256:{}", "8".repeat(64)).parse()?, source: unsigned(busybox) },
    ];
    let plan = Plan::named(&document, environment, &placement, &images, zirbana_deployment::Inventory::default());
    let (text, rows) = (plan.to_string(), serde_json::to_string_pretty(&plan)?);
    let shown = [&text, &rows].iter().any(|printed| printed.contains("Aladdin") || printed.contains("open sesame"));
    assert!(!shown, "an image signed by `ghcr.io` as `Aladdin` with `open sesame` printed {text}{rows}");
    let rendered = serde_json::to_value(&plan)?;
    let instances = rendered.get("instances").and_then(Value::as_array).ok_or(Failure::Plan("the named service instances"))?;
    let main = instances.iter().find(|row| row.get("id").and_then(Value::as_str) == Some("instance:main")).ok_or(Failure::Plan("the explicitly declared PostgreSQL instance"))?;
    assert_eq!(main.get("on").and_then(Value::as_str), Some("box"));
    assert_eq!(main.pointer("/ready/6432/exec/0").and_then(Value::as_str), Some("psql"));
    assert_eq!(main.pointer("/shares/0/extensions"), Some(&json!([{"name":"vector","version":"0.8.7"}])));
    assert_eq!(main.pointer("/shares/0/settings"), Some(&json!({"statement_timeout":"2s","jit":false})));
    let expected = [
        ("/applications/portfolio/needs/db/instance", json!("main")),
        ("/applications/portfolio/settings/ZIRBANA_BANNER/source", json!("environment")),
        ("/applications/portfolio/processes/web/on", json!({"box":2,"web":1})),
        ("/applications/portfolio/processes/web/port", json!(3000)),
        ("/applications/portfolio/processes/work/gpus", json!(1)),
        ("/applications/portfolio/processes/work/once", json!(true)),
        ("/routes/0", json!({"name":"prod-api.example.com/v1","to":"portfolio.web"})),
        ("/images/0", json!({"reference":index,"registry":"ghcr.io","digest":format!("sha256:{}", "9".repeat(64))})),
    ];
    assert_eq!(expected.each_ref().map(|(path, _)| (*path, rendered.pointer(path))), expected.each_ref().map(|(path, value)| (*path, Some(value))));
    assert!(!rows.contains("base banner") && !rows.contains("environment banner"));
    assert!(text.contains("signed by ghcr.io") && text.contains("mail jobs") && text.contains("vector 0.8.7"));
    Ok(())
}
