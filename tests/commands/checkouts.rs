use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use axum::http::{StatusCode, Uri};
use axum::routing::get;
use axum::{Json, Router, extract};
use rstest::rstest;
use serde_json::json;
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::time::timeout;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::{Address, LOCAL, ProcessReference};
use zirbana_deployment::definition::Language;
use zirbana_deployment::development::cleanup::Removed;
use zirbana_deployment::development::sessions::SessionProcess;
use zirbana_deployment::host::ownership::{Component, NAMESPACE, checkout};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::state::checkouts::{Checkout, CheckoutDocker};
use zirbana_deployment::state::work::Work;
use zirbana_deployment::state::work::workloads::{Attempt, Purpose, TaskRun};
use zirbana_docker::Label;
use zirbana_provisioning::graph::Action;

use super::{CommandOutput, Project, WITHIN, given_time, serve};

// --- [FIXTURES] ------------------------------------------------------------------------

const UNUSED: &str = "1.4.2";

fn unused_engine(project: &Project) -> io::Result<PathBuf> {
    let folder = EngineHome::User(project.home.path()).path(Location::Engines).join(UNUSED);
    fs_err::create_dir_all(&folder)?;
    Ok(folder)
}

// --- [ENGINES]

const FORMER: &str = "former";
const CURRENT: &str = "current";

struct Engine<'text> {
    status: StatusCode = StatusCode::OK,
    id: &'text str,
    volumes: Vec<String> = Vec::new(),
    warning: &'text str = "",
}

impl Engine<'_> {
    fn serve(&self, socket: &Path) -> io::Result<AbortOnDropHandle<io::Result<()>>> {
        let volumes = self.volumes.iter().map(|name| json!({ "Name": name, "Driver": "local", "Mountpoint": "/", "Labels": {}, "Scope": "local", "Options": {} })).collect::<Vec<_>>();
        let (status, info, listed) = (self.status, json!({ "ID": self.id }).to_string(), json!({ "Volumes": volumes, "Warnings": [self.warning] }).to_string());
        let router = Router::new().fallback(async move |asked: Uri| match asked.path().rsplit('/').next() {
            Some("info") => (status, info),
            Some("volumes") => (StatusCode::OK, listed),
            Some("networks" | "json") => (StatusCode::OK, "[]".to_owned()),
            _ => (StatusCode::NOT_FOUND, json!({ "message": "absent" }).to_string()),
        });
        serve(socket, router)
    }
}

async fn bound(project: &Project) -> Result<(PathBuf, CheckoutDocker), Box<dyn Error>> {
    let folder = fs_err::canonicalize(&project.folder)?;
    let docker = CheckoutDocker { daemon: FORMER.to_owned(), socket: project.home.path().join("former.sock") };
    let binding = project.update_state(LOCAL, |state| {
        state.checkout = Some(Checkout { folder: folder.as_os_str().to_owned(), disk: None, docker: Some(docker.clone()), guest: None, ports: BTreeMap::new(), .. });
        Ok(())
    });
    binding.await?;
    Ok((folder, docker))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CLEANUP]

#[test]
fn prune_forgets_a_checkout_once_its_folder_is_gone() -> io::Result<()> {
    let project =
        Project::new(&[("backend.ts", r#"export default { schema: "<version>", backend: "tools", apps: [{ id: "app:web", source: { python: { path: "./web" } } }] };"#), ("web/main.py", "")])?;
    let root = fs_err::canonicalize(&project.folder)?;
    let records = EngineHome::User(project.home.path()).path(Location::Checkout { project: &checkout(&literal!(Name, "tools"), &root).name });
    let generated = project.engine(&["generate"]).output()?;
    assert_eq!(ExitCode::try_from(generated.status), Ok(ExitCode::Ok), "{generated:?}");
    let prune = || CommandOutput::capture(project.engine(&["prune", "--json"]).current_dir(project.home.path()))?.report::<Removed>(ExitCode::Ok);
    assert_eq!((prune()?.checkouts, fs_err::exists(&records)?), (Vec::new(), true));
    fs_err::remove_dir_all(&project.folder)?;
    assert_eq!((prune()?.checkouts, fs_err::exists(records)?), (vec![root], false));
    Ok(())
}

#[test]
fn prune_reports_what_it_removed_beside_a_docker_it_cannot_reach() -> io::Result<()> {
    let project = Project::new(&[])?;
    let unused = unused_engine(&project)?;
    fs_err::os::unix::fs::symlink(project.docker(), project.docker())?;
    let removed = CommandOutput::capture(&mut project.engine(&["prune", "--json"]))?.report::<Removed>(ExitCode::Unavailable)?;
    assert_eq!((removed.engines, fs_err::exists(unused)?), (BTreeSet::from([UNUSED.to_owned()]), false));
    Ok(())
}

#[tokio::test]
async fn prune_reports_what_it_removed_before_its_time_ran_out_on_docker() -> io::Result<()> {
    let project = Project::new(&[])?;
    let _stalled = UnixListener::bind(project.docker())?;
    let pruning = async |limit: Duration| {
        let unused = unused_engine(&project)?;
        let removed = CommandOutput::capture(&mut project.engine_within(limit, &["prune", "--json"]))?.report::<Removed>(ExitCode::TempFail)?;
        Ok((removed.engines == BTreeSet::from([UNUSED.to_owned()])).then_some(unused))
    };
    assert!(!fs_err::exists(given_time(pruning).await?)?);
    Ok(())
}

#[test]
fn a_second_prune_leaves_the_work_to_the_one_that_runs() -> io::Result<()> {
    let project = Project::new(&[])?;
    let unused = unused_engine(&project)?;
    let running = fs_err::File::create(EngineHome::User(project.home.path()).path(Location::MaintenanceLock))?;
    let prune = || CommandOutput::capture(&mut project.engine(&["prune", "--json"]))?.report::<Removed>(ExitCode::Ok);
    running.lock()?;
    assert_eq!((prune()?.engines, fs_err::exists(&unused)?), (BTreeSet::new(), true));
    running.unlock()?;
    assert_eq!((prune()?.engines, fs_err::exists(unused)?), (BTreeSet::from([UNUSED.to_owned()]), false));
    Ok(())
}

// --- [ENGINE_OF_A_CHECKOUT]

#[rstest]
#[case::removed(None, ExitCode::Ok)]
#[case::replaced_at_its_socket(Some(Engine { id: "other", .. }), ExitCode::Ok)]
#[case::without_the_data(Some(Engine { id: FORMER, .. }), ExitCode::Ok)]
#[case::with_the_data(Some(Engine { id: FORMER, volumes: vec!["main".to_owned()], .. }), ExitCode::DataErr)]
#[case::with_volumes_it_cannot_list(Some(Engine { id: FORMER, warning: "volume driver unavailable", .. }), ExitCode::Unavailable)]
#[case::without_an_answer(Some(Engine { status: StatusCode::INTERNAL_SERVER_ERROR, id: FORMER, .. }), ExitCode::Unavailable)]
#[tokio::test]
async fn a_checkout_leaves_its_engine_only_when_that_holds_nothing_of_it(#[case] former: Option<Engine<'_>>, #[case] status: ExitCode) -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[(Language::TypeScript.file(), "throw new Error('rebind needs no evaluation')"), ("web/server.js", "")])?;
    let (root, original) = bound(&project).await?;
    let owner = checkout(&literal!(Name, "tools"), &root);
    let former = former.map(|engine| Engine { volumes: engine.volumes.iter().map(|name| owner.container_name(name)).collect(), ..engine });
    let _current = Engine { id: CURRENT, .. }.serve(&project.docker())?;
    let _former = former.as_ref().map(|engine| engine.serve(&original.socket)).transpose()?;
    let answer = Command::from(project.engine(&["rebind", FORMER])).current_dir(project.path("web")).output().await?;
    let held = project.store(LOCAL)?.read(&literal!(Name, LOCAL)).await?.checkout.and_then(|checkout| checkout.docker);
    let binding = match status {
        ExitCode::Ok => CheckoutDocker { daemon: CURRENT.to_owned(), socket: fs_err::canonicalize(project.docker())? },
        _ => original,
    };
    assert_eq!((ExitCode::try_from(answer.status), held), (Ok(status), Some(binding)), "{answer:?}");
    Ok(())
}

#[tokio::test]
async fn the_command_a_refusal_prints_frees_a_deleted_checkout_for_prune() -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let (root, _) = bound(&project).await?;
    let store = project.store(LOCAL)?;
    let records = EngineHome::User(project.home.path()).path(Location::Checkout { project: &checkout(&literal!(Name, "tools"), &root).name });
    fs_err::remove_dir_all(&project.folder)?;
    let _current = Engine { id: CURRENT, .. }.serve(&project.docker())?;
    let run = async |arguments: &[&str]| Command::from(project.engine(arguments)).current_dir(project.home.path()).output().await.map(CommandOutput::from);
    let refused = run(&["prune"]).await?;
    assert_eq!((&refused.status, fs_err::exists(&records)?), (&Ok(ExitCode::DataErr), true), "{refused:?}");
    let printed = refused.stderr.split('`').find_map(|text| shlex::split(text.strip_prefix("zirbana ")?)).ok_or_else(|| format!("{refused:?}"))?;
    let arguments = printed.iter().map(String::as_str).collect::<Vec<_>>();
    let rebound = run(&arguments).await?;
    assert_eq!(rebound.status, Ok(ExitCode::Ok), "{rebound:?}");
    let stale = run(&arguments).await?;
    let held = store.read(&literal!(Name, LOCAL)).await?.checkout.and_then(|checkout| checkout.docker);
    let current = CheckoutDocker { daemon: CURRENT.to_owned(), socket: fs_err::canonicalize(project.docker())? };
    assert_eq!((&stale.status, held), (&Ok(ExitCode::DataErr), Some(current)), "{stale:?}");
    let pruned = run(&["prune", "--json"]).await?.report::<Removed>(ExitCode::Ok)?;
    assert_eq!((pruned.checkouts, fs_err::exists(records)?), (vec![root], false));
    Ok(())
}

// --- [SESSIONS]

#[tokio::test]
async fn a_session_process_takes_no_socket_from_another_and_removes_no_file_it_finds_there() -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let _docker = Engine { id: CURRENT, .. }.serve(&project.docker())?;
    let engine = zirbana_deployment::host::engine::Engine::read(env!("CARGO_BIN_EXE_zirbana").into())?;
    let endpoint = SessionProcess::new(project.home.path(), &engine, &project.docker(), CURRENT.to_owned())?.endpoint();
    let served = async || {
        let mut command = Command::from(project.engine(&["internal", "leases", "--daemon", CURRENT, "--reaper", "false", "--docker-socket"]));
        let output = timeout(WITHIN, command.arg(project.docker()).kill_on_drop(true).output()).await??;
        Ok::<_, io::Error>(CommandOutput::from(output))
    };
    fs_err::create_dir_all(endpoint.socket.with_file_name(""))?;
    let other = endpoint.claim()?;
    let second = served().await?;
    assert_eq!(second.status, Ok(ExitCode::TempFail), "beside a process that has the socket: {second:?}");
    drop(other);
    fs_err::write(&endpoint.socket, "notes")?;
    let refused = served().await?;
    assert_eq!((&refused.status, fs_err::read_to_string(&endpoint.socket)?.as_str()), (&Ok(ExitCode::Unavailable), "notes"), "{refused:?}");
    Ok(())
}

// --- [LOGS]

#[tokio::test]
async fn the_logs_of_a_task_that_ended_are_those_of_its_recorded_run() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(&json!({ "apps": [{ "id": "app:site", "source": { "node": { "path": "./site" } }, "processes": { "migrate": { "entry": ["true"], "run": "release" } } }] }))?;
    let task = "app:site/process:migrate".parse::<ProcessReference>()?;
    let owner = checkout(&literal!(Name, "tools"), &fs_err::canonicalize(&project.folder)?);
    let latest = Uuid::from_u128(1);
    let at = "2026-12-24T10:00:00.000000000Z";
    let run = TaskRun { purpose: Purpose::Seed("app:site/database:db".parse()?), target: None, id: latest.to_string(), at: at.parse()?, timeout: None, exit: None };
    let address = Address::from(&task);
    let running = project.update_state(LOCAL, |state| {
        state.records.entry(address.clone()).or_default().intend(&address, Action::Run, Work::None, Some(Attempt::Started(run).into()), None)?;
        Ok(())
    });
    running.await?;
    let component = Component::Process { process: task.clone(), replica: None };
    let summary = |id: Uuid| {
        let name = owner.container_name(format_args!("app.{}.{id}", task.hostname()));
        let mut labels = owner.labels();
        labels.extend([(NAMESPACE.key(Label::Name), name.clone()), component.label()]);
        json!({ "Id": id, "Names": [format!("/{name}")], "State": "exited", "Labels": labels })
    };
    let held = [Uuid::nil(), latest, Uuid::max()].map(summary);
    let logs = async move |extract::Path((_version, id)): extract::Path<(String, Uuid)>| {
        let line = format!("{at} \"{id}\"\n");
        let length = u32::try_from(line.len()).map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        Ok::<_, StatusCode>([&[1, 0, 0, 0], length.to_be_bytes().as_slice(), line.as_bytes()].concat())
    };
    let router = Router::new().route("/{version}/containers/json", get(async move || Json(held))).route("/{version}/containers/{id}/logs", get(logs)).fallback(async || Json(json!({})));
    let _docker = serve(&project.docker(), router)?;
    for asked in [Address::from(&task), Address::from(&task.app)].map(|address| address.to_string()) {
        let answer = CommandOutput::from(Command::from(project.engine(&["logs", &asked])).output().await?);
        assert_eq!(answer.report::<Uuid>(ExitCode::Ok)?, latest, "{asked}");
    }
    Ok(())
}
