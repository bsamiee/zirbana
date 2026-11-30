use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bollard_stubs::models::{ContainerCreateBody, ContainerUpdateBody, NetworkCreateRequest, VolumeCreateRequest};
use nonempty_collections::{NEVec, nev};
use oci_spec::OciSpecError;
use rstest::rstest;
use zirbana_docker::{Guest, Steps, Wanted};
use zirbana_document::{DocumentError, Refusal, Registry, Scope, Secret, Subject, literal};
use zirbana_image::{AuthConfig, AuthConfigError, Image, ImageSource, RegistryAuth, selector};
use zirbana_plan::{EngineHome, placed, unheld};
use zirbana_planner::plan::{Install, Local, Plan, installed};
use zirbana_planner::supervisor::{Act, Change, File, Kind, State, tend};

use crate::document::decode;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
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
    #[error("the auth config holds no credential")]
    Unheld,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn signed(reference: &str, host: &str) -> Result<ImageSource, Failure> {
    let held = r#"{"auths":{"ghcr.io":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="}}}"#.parse::<AuthConfig>()?;
    let credential = held.auths.into_values().next().ok_or(Failure::Unheld)?;
    Ok(ImageSource::Registry { reference: reference.to_owned(), signer: Some(RegistryAuth { host: Registry::try_new(host)?, credential }) })
}

fn unsigned(reference: String) -> ImageSource { ImageSource::Registry { reference, signer: None } }

// --- [SECRETS]

#[rstest]
#[case::first_set_held_whole(&["API_KEY", "ROOT_KEY"], vec![])]
#[case::second_set_held_whole(&["CLIENT_ID", "CLIENT_SECRET", "ROOT_KEY"], vec![])]
#[case::half_of_a_set(&["CLIENT_SECRET", "ROOT_KEY"], vec![Secret::Credential(&[&["API_KEY"], &["CLIENT_ID", "CLIENT_SECRET"]])])]
#[case::names_that_are_no_set_s_variables(&["API", "CLIENT", "ROOT_KEY"], vec![Secret::Credential(&[&["API_KEY"], &["CLIENT_ID", "CLIENT_SECRET"]])])]
#[case::each_unheld_secret_refused(&[], vec![Secret::Named(literal!(VariableName, "ROOT_KEY")), Secret::Credential(&[&["API_KEY"], &["CLIENT_ID", "CLIENT_SECRET"]])])]
fn credential_is_held_where_every_variable_of_one_of_its_sets_is(#[case] held: &[&str], #[case] refused: Vec<Secret>) {
    let wanted = BTreeMap::from([(Secret::Credential(&[&["API_KEY"], &["CLIENT_ID", "CLIENT_SECRET"]]), Subject::Backend), (Secret::Named(literal!(VariableName, "ROOT_KEY")), Subject::Backend)]);
    let holding = held.iter().map(|name| (*name).to_owned()).collect::<BTreeSet<_>>();
    let want = refused.into_iter().map(|secret| Refusal::Unresolved { subject: Subject::Backend, names: Subject::Secret(secret), within: Box::new(Subject::Local) }).collect();
    assert_eq!(unheld(wanted, &holding, &Subject::Local), NEVec::try_from_vec(want).map_or(Ok(()), Err), "held {held:?}");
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
    let timer = Change { name: tend(EngineHome::User(home)), scope: Scope::User, act: want, upload: None, ready: None };
    assert_eq!(install, Install { version: env!("CARGO_PKG_VERSION").to_owned(), differs: true, timer }, "held {held:?}, state {state:?}");
}

const fn reloaded(files: BTreeMap<PathBuf, File>) -> Act { Act::Reload { files, within: Duration::from_secs(11) } }

// --- [LOCAL]

#[rstest]
#[case::never_made(Guest::Make, "start")]
#[case::stopped(Guest::Made { running: false, edits: None }, "start")]
#[case::running(Guest::Made { running: true, edits: None }, "unchanged")]
#[case::stopped_at_another_size(Guest::Made { running: false, edits: Some(nev![".memory = \"2147483648\"".to_owned()]) }, "restart")]
fn guest_line_names_what_the_guest_needs_first(#[case] guest: Guest, #[case] act: &str) -> Result<(), Failure> {
    #[derive(serde::Deserialize)]
    struct Guested {
        guest: String,
    }
    let timer = Change { name: "zirbana.tend".to_owned(), scope: Scope::User, act: Act::Unchanged, upload: None, ready: None };
    let install = Install { version: "1.4.2".to_owned(), differs: false, timer };
    let containers = Some(Steps { prepared: Vec::new(), waves: Vec::new(), cleared: Vec::new() });
    let plan = Plan::Local(Local { guest: Some(guest), restarted: Vec::new(), install: vec![install], acquisitions: Vec::new(), containers, daemons: Vec::new() });
    let Guested { guest: said } = serde_path_to_error::deserialize(serde_json::to_value(&plan)?)?;
    assert_eq!((plan.to_string().lines().next().map(str::to_owned), said), (Some(format!("guest: {act}")), act.to_owned()), "{plan:?}");
    Ok(())
}

#[test]
fn local_plan_prints_each_change_in_the_order_apply_takes() -> Result<(), Failure> {
    let change = |name: &str, scope, act| Change { name: name.to_owned(), scope, act, upload: None, ready: None };
    let member = "sha256:5dc9978190a960d97093daa31428391acc282501de334a24f7b73d58063d901e";
    let blank = selector(&Image { name: String::new(), digest: member.parse()?, routes: nev![unsigned(String::new())] });
    let wanted = |name: &str| Wanted { name: name.to_owned(), body: ContainerCreateBody::default(), started: true, gate: None, image: blank.clone(), uploads: Vec::new() };
    let routes = nev![unsigned(format!("ghcr.io/bsamiee/zirbana-postgres:19@{member}")), unsigned(format!("docker.io/bsamiee/zirbana-postgres:19@{member}"))];
    let app = "sha256:9a8b7c6d5e4f30211f2e3d4c5b6a79880f1e2d3c4b5a69788796a5b4c3d2e1f0";
    let acquisitions = vec![
        Image { name: member.to_owned(), digest: member.parse()?, routes },
        Image { name: "ghcr.io/bsamiee/app:1".to_owned(), digest: app.parse()?, routes: nev![signed("ghcr.io/bsamiee/app:1", "ghcr.io")?] },
    ];
    let containers = Steps {
        prepared: vec![
            zirbana_docker::Change::CreateNetwork(NetworkCreateRequest { name: "zirbana.tools.local".to_owned(), ..NetworkCreateRequest::default() }),
            zirbana_docker::Change::CreateVolume { name: "zirbana.tools.local.postgres".to_owned(), body: VolumeCreateRequest::default() },
            zirbana_docker::Change::Remove { name: "zirbana.tools.local.old".to_owned() },
        ],
        waves: vec![
            vec![
                zirbana_docker::Change::Create(wanted("zirbana.tools.local.postgres")),
                zirbana_docker::Change::Recreate(wanted("zirbana.tools.local.cache")),
                zirbana_docker::Change::Update { name: "zirbana.tools.local.queue".to_owned(), body: ContainerUpdateBody::default() },
                zirbana_docker::Change::Unchanged { name: "zirbana.tools.local.mail".to_owned() },
            ],
            vec![zirbana_docker::Change::Create(wanted("zirbana.tools.local.postgres-pgbouncer"))],
        ],
        cleared: vec![zirbana_docker::Change::RemoveNetwork { name: "zirbana.tools.other".to_owned() }],
    };
    let removed = BTreeSet::from([PathBuf::from("/etc/systemd/system/zirbana.tools.local.sync.service")]);
    let daemons = vec![
        vec![change("zirbana.tools.local.sync", Scope::System, Act::Remove { paths: removed, within: Duration::from_secs(11) })],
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
    let plan = Plan::Local(Local { guest: Some(guest), restarted, install, acquisitions, containers: Some(containers), daemons });
    let (text, rows) = (plan.to_string(), serde_json::to_string_pretty(&plan)?);
    let shown = [&text, &rows].iter().any(|printed| printed.contains("Aladdin") || printed.contains("open sesame"));
    assert!(!shown, "a pull signed by `ghcr.io` as `Aladdin` with `open sesame` printed {text}{rows}");
    insta::with_settings!({ prepend_module_to_snapshot => false }, {
        insta::assert_snapshot!("plan-local", text);
        insta::assert_snapshot!("plan-local-json", rows);
    });
    Ok(())
}

#[test]
fn local_plan_whose_docker_does_not_answer_plans_its_containers_once_it_does() -> Result<(), Failure> {
    let change = |name: &str, act| Change { name: name.to_owned(), scope: Scope::User, act, upload: None, ready: None };
    let install = Install { version: "1.4.2".to_owned(), differs: false, timer: change("zirbana.tend", Act::Unchanged) };
    let daemons = vec![vec![change("zirbana.tools.local.sync", Act::Load(BTreeMap::new()))]];
    let plan = Plan::Local(Local { guest: None, restarted: Vec::new(), install: vec![install], acquisitions: Vec::new(), containers: None, daemons });
    let rows = serde_json::to_string_pretty(&plan)?;
    insta::with_settings!({ prepend_module_to_snapshot => false }, {
        insta::assert_snapshot!("plan-local-unanswered", plan.to_string());
        insta::assert_snapshot!("plan-local-unanswered-json", rows);
    });
    Ok(())
}

// --- [PLACED]

#[test]
fn named_environment_prints_each_image_and_its_signer_where_each_thing_runs_what_each_process_needs_and_each_route() -> Result<(), Failure> {
    let document = decode(&format!(
        r#"{{"schema":"<version>","backend":"studio","network":"tailscale.tailnet","forms":["doppler.project","cloudflare.r2"],
        "apps":[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"needs":{{"db":{{"postgres":{{}}}},"files":{{"bucket":{{}}}}}},
            "processes":{{"web":{{"port":3000,"memory":"512MiB","cpus":2}},"work":{{"entry":["node","dist/work.js","--queue","mail jobs"],"once":true,"gpus":1}}}}}}],
        "environments":[{{"id":"environment:production","label":"prod","zone":{{"cloudflare.zone":{{"id":"zone:example.com"}}}},"forms":["cloudflare.r2"],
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
        Image { name: index.to_owned(), digest: format!("sha256:{}", "9".repeat(64)).parse()?, routes: nev![signed(index, "ghcr.io")?] },
        Image { name: busybox.clone(), digest: format!("sha256:{}", "8".repeat(64)).parse()?, routes: nev![unsigned(busybox)] },
    ];
    let plan = Plan::Placed { placement, images };
    let (text, rows) = (plan.to_string(), serde_json::to_string_pretty(&plan)?);
    let shown = [&text, &rows].iter().any(|printed| printed.contains("Aladdin") || printed.contains("open sesame"));
    assert!(!shown, "an image signed by `ghcr.io` as `Aladdin` with `open sesame` printed {text}{rows}");
    insta::with_settings!({ prepend_module_to_snapshot => false }, {
        insta::assert_snapshot!("plan-placed", text);
        insta::assert_snapshot!("plan-placed-json", rows);
    });
    Ok(())
}
