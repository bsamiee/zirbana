use core::assert_matches;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router, extract};
use itertools::Itertools;
use rstest::rstest;
use serde_json::json;
use sysexits::ExitCode;
use tokio::net::UnixListener;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::{Address, LOCAL, ProcessReference};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Process, ProcessRun, app, backend, node};
use zirbana_deployment::definition::Language;
use zirbana_deployment::development::cleanup::Removed;
use zirbana_deployment::development::sessions::SessionProcess;
use zirbana_deployment::host::ownership::{Component, NAMESPACE};
use zirbana_deployment::host::paths::Location;
use zirbana_deployment::state::ClaimStore;
use zirbana_deployment::state::checkouts::{Checkout, CheckoutDocker};
use zirbana_deployment::state::work::Work;
use zirbana_deployment::state::work::workloads::{Attempt, Purpose, TaskRun};
use zirbana_docker::Label;
use zirbana_docker_tests::{Engine, serve};
use zirbana_leases::LeaseError;
use zirbana_leases::server::wait_ready;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Request;

use super::{Invocation, Project, WITHIN, hurried};

// --- [VALUES] --------------------------------------------------------------------------

const UNUSED: &str = "1.4.2";
const FORMER: &str = "former";
const CURRENT: &str = "current";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn binding(store: &ClaimStore) -> Outcome<Option<CheckoutDocker>> { Ok(store.read(&literal!(Name, LOCAL)).await?.checkout.and_then(|checkout| checkout.docker)) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn unused_engine(project: &Project) -> io::Result<PathBuf> {
    let folder = project.place(Location::Engines).join(UNUSED);
    fs_err::create_dir_all(&folder)?;
    Ok(folder)
}

fn former_docker(project: &Project) -> CheckoutDocker { CheckoutDocker { daemon: FORMER.to_owned(), socket: project.home.path().join("former.sock") } }

async fn recorded(project: &Project, docker: Option<CheckoutDocker>) -> Outcome<PathBuf> {
    let folder = fs_err::canonicalize(&project.folder)?;
    let checkout = Checkout { folder: folder.clone().into_os_string(), disk: None, docker, guest: None, .. };
    project.update_state(LOCAL, |state| state.checkout = Some(checkout)).await?;
    Ok(folder)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CLEANUP]

#[tokio::test]
async fn prune_reports_the_engine_and_the_checkout_it_removed_beside_a_docker_it_cannot_reach() -> Outcome {
    let project = Project::new(&[])?;
    let (unused, folder) = (unused_engine(&project)?, recorded(&project, None).await?);
    fs_err::remove_dir_all(&folder)?;
    fs_err::os::unix::fs::symlink(project.docker(), project.docker())?;
    let (status, removed) = project.at_home(&["prune"]).answered::<Removed>().await?;
    assert_eq!((status, removed.engines, removed.checkouts), (ExitCode::Unavailable, BTreeSet::from([UNUSED.to_owned()]), vec![folder]), "beside a deleted checkout that never had a Docker");
    assert!(!fs_err::exists(unused)?, "the engine is reported and still there");
    Ok(())
}

#[tokio::test]
async fn prune_reports_what_it_removed_before_its_time_ran_out_on_docker() -> Outcome {
    let project = Project::new(&[])?;
    let (unused, _stalled) = (unused_engine(&project)?, UnixListener::bind(project.docker())?);
    let is_removed = async || {
        while fs_err::exists(&unused)? {
            sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, io::Error>(())
    };
    let (_, pruning, ()) = hurried(&mut project.engine(&["prune", "--json"]), is_removed).await?;
    let (status, removed) = pruning.answered::<Removed>().await?;
    assert_eq!((status, removed.engines), (ExitCode::TempFail, BTreeSet::from([UNUSED.to_owned()])));
    Ok(())
}

#[tokio::test]
async fn a_second_prune_leaves_the_work_to_the_one_that_runs() -> Outcome {
    let project = Project::new(&[])?;
    let unused = unused_engine(&project)?;
    let running = fs_err::File::create(project.place(Location::MaintenanceLock))?;
    let prune = async || project.engine(&["prune"]).answer::<Removed>().await;
    running.lock()?;
    assert_eq!((prune().await?.engines, fs_err::exists(&unused)?), (BTreeSet::new(), true));
    running.unlock()?;
    assert_eq!((prune().await?.engines, fs_err::exists(unused)?), (BTreeSet::from([UNUSED.to_owned()]), false));
    Ok(())
}

// --- [BINDINGS]

#[rstest]
#[case::removed(None, ExitCode::Ok, CURRENT)]
#[case::replaced_at_its_socket(Some(Engine { id: "other", .. }), ExitCode::Ok, CURRENT)]
#[case::without_the_data(Some(Engine { id: FORMER, .. }), ExitCode::Ok, CURRENT)]
#[case::with_the_data(Some(Engine { id: FORMER, volumes: vec!["main".to_owned()], .. }), ExitCode::DataErr, FORMER)]
#[case::with_volumes_it_cannot_list(Some(Engine { id: FORMER, warning: "volume driver unavailable", .. }), ExitCode::Unavailable, FORMER)]
#[case::without_an_answer(Some(Engine { status: StatusCode::INTERNAL_SERVER_ERROR, id: FORMER, .. }), ExitCode::Unavailable, FORMER)]
#[tokio::test]
async fn a_checkout_leaves_its_engine_only_when_that_holds_nothing_of_it(#[case] former: Option<Engine<'_>>, #[case] status: ExitCode, #[case] bound_to: &str) -> Outcome {
    let project = Project::new(&[(Language::TypeScript.file(), "throw new Error('rebind needs no evaluation')"), ("web/server.js", "")])?;
    let (bound, owner) = (former_docker(&project), project.checkout()?);
    recorded(&project, Some(bound.clone())).await?;
    let former = former.map(|engine| Engine { volumes: engine.volumes.iter().map(|name| owner.container_name(name)).collect(), ..engine });
    let _current = Engine { id: CURRENT, .. }.serve(&project.docker())?;
    let _former = former.as_ref().map(|engine| engine.serve(&bound.socket)).transpose()?;
    let answer = project.engine(&["rebind", FORMER]).current_dir(project.path("web")).within(WITHIN).await?;
    let daemon = binding(&project.store(LOCAL)?).await?.map(|docker| docker.daemon);
    assert_eq!((ExitCode::try_from(answer.status)?, daemon.as_deref()), (status, Some(bound_to)), "{answer:?}");
    Ok(())
}

#[tokio::test]
async fn the_command_a_refusal_prints_frees_a_deleted_checkout_for_prune() -> Outcome {
    let project = Project::new(&[])?;
    let (folder, records, store) = (recorded(&project, Some(former_docker(&project))).await?, project.state_folder(LOCAL)?, project.store(LOCAL)?);
    fs_err::remove_dir_all(&folder)?;
    let _current = Engine { id: CURRENT, .. }.serve(&project.docker())?;

    let refusal = project.at_home(&["prune"]).refused(ExitCode::DataErr).await?;
    assert!(fs_err::exists(&records)?, "{refusal}");
    let printed = refusal.split('`').find_map(|text| shlex::split(text.strip_prefix("zirbana ")?)).ok_or_else(|| format!("no command in {refusal}"))?;
    let rebind = printed.iter().map(String::as_str).collect_vec();
    project.at_home(&rebind).text().await?;
    let stale = project.at_home(&rebind).refused(ExitCode::DataErr).await?;
    let current = CheckoutDocker { daemon: CURRENT.to_owned(), socket: fs_err::canonicalize(project.docker())? };
    assert_eq!(binding(&store).await?, Some(current), "{stale}");
    let pruned = project.at_home(&["prune"]).answer::<Removed>().await?;
    assert_eq!((pruned.checkouts, fs_err::exists(records)?), (vec![folder], false));
    Ok(())
}

// --- [SESSIONS]

#[tokio::test]
async fn a_session_process_serves_no_other_docker_takes_no_socket_from_another_and_removes_no_file_it_finds_there() -> Outcome {
    let project = Project::new(&[])?;
    let _docker = Engine { id: CURRENT, .. }.serve(&project.docker())?;
    let engine = zirbana_deployment::host::engine::Engine::read(env!("CARGO_BIN_EXE_zirbana").into())?;
    let endpoint = SessionProcess::new(project.home.path(), &engine, CheckoutDocker { daemon: CURRENT.to_owned(), socket: project.docker() })?.endpoint();
    let served = async |daemon: &str| project.engine(&["internal", "leases", "--daemon", daemon, "--reaper", "false", "--docker-socket"]).arg(project.docker()).within(WITHIN).await;
    fs_err::create_dir_all(endpoint.socket.with_file_name(""))?;
    let elsewhere = served(FORMER).await?;
    assert_matches!(wait_ready(elsewhere.stdout.as_slice()).await, Err(LeaseError::Refused(refused)) if refused.message().contains(FORMER), "at a socket that reaches another Docker: {elsewhere:?}");
    let other = endpoint.claim()?;
    let second = served(CURRENT).await?;
    assert_eq!(ExitCode::try_from(second.status), Ok(ExitCode::TempFail), "beside a process that has the socket: {second:?}");
    drop(other);
    fs_err::write(&endpoint.socket, "notes")?;
    let refused = served(CURRENT).await?;
    assert_eq!((ExitCode::try_from(refused.status)?, fs_err::read_to_string(&endpoint.socket)?.as_str()), (ExitCode::Unavailable, "notes"), "{refused:?}");
    Ok(())
}

// --- [LOGS]

#[tokio::test]
async fn the_logs_of_a_task_that_ended_are_those_of_its_recorded_run() -> Outcome {
    let site = app("site", node("./site")).processes("migrate", Process::new().entry(["true"]).run(ProcessRun::release()));
    let project = Project::declaring(&backend("tools").apps(&site))?;
    let task = site.select("migrate").address().parse::<ProcessReference>()?;
    let (owner, latest, at) = (project.checkout()?, Uuid::from_u128(1), "2026-12-24T10:00:00.000000000Z");
    let run = TaskRun { purpose: Purpose::Seed("app:site/database:db".parse()?), target: None, id: latest.to_string(), at: at.parse()?, timeout: None, exit: None };
    let running = Request { receipt: Some(Attempt::Started(run).into()), ..Request::new(Action::Run, Work::None) };
    project.update_state(LOCAL, |state| state.place(&Address::from(&task), running)).await?;

    let component = Component::Process { process: task.clone(), replica: None };
    let held = [Uuid::nil(), latest, Uuid::max()].map(|id| {
        let name = owner.container_name(format_args!("app.{}.{id}", task.hostname()));
        let labels = owner.labels().into_iter().chain([(NAMESPACE.key(Label::Name), name.clone()), component.label()]).collect::<BTreeMap<_, _>>();
        json!({ "Id": id, "Names": [format!("/{name}")], "State": "exited", "Labels": labels })
    });
    let logs = async move |extract::Path((_version, id)): extract::Path<(String, Uuid)>| {
        let line = format!("{at} {id}\n");
        let length = u32::try_from(line.len()).map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        Ok::<_, StatusCode>([&[1, 0, 0, 0], length.to_be_bytes().as_slice(), line.as_bytes()].concat())
    };
    let ended = async |extract::Path((_version, id)): extract::Path<(String, Uuid)>| Json(json!({ "Id": id, "State": { "Status": "exited" } }));
    let router = Router::new()
        .route("/{version}/containers/json", get(async move || Json(held)))
        .route("/{version}/containers/{id}/json", get(ended))
        .route("/{version}/containers/{id}/logs", get(logs))
        .fallback(async || Json(json!({})));
    let _docker = serve(&project.docker(), router)?;
    for asked in [site.select("migrate").address(), site.address()] {
        assert_eq!(project.engine(&["logs", &asked]).text().await?, format!("{latest}\n"), "{asked}");
    }
    Ok(())
}
