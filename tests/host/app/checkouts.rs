use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::io;
use std::process::Output;
use std::sync::Arc;

use axum::Router;
use axum::http::{StatusCode, Uri};
use bollard::query_parameters::ListImagesOptions;
use itertools::Itertools;
use jiff::Timestamp;
use redis::aio::MultiplexedConnection;
use redis::{AsyncTypedCommands, Client, ConnectionAddr, IntoConnectionInfo, RedisConnectionInfo};
use rustix::process::Signal;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::development::cleanup;
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::state::record::Instance;
use zirbana_docker::expiry::Deadline;
use zirbana_docker_tests::Object;
use zirbana_faults::{Fault, Line, wire};
use zirbana_placement::catalog::Generated;
use zirbana_state::StateFailure;
use zirbana_valkey::PORT;

use super::up::site;
use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;
use crate::support::services::{credential, recorded_port};
use crate::support::{BUSYBOX, own, own_project, session_on, signal_worker, succeeded, unique};

// --- [VALUES] --------------------------------------------------------------------------

const LOGIN: &str = "notes_sessions";
const KEY: &str = "notes_sessions:color";
const WORD: &str = "indigo";

// --- [FIXTURES] ------------------------------------------------------------------------

fn sessions() -> Value { json!({ "apps": [{ "id": "app:notes", "source": { "image": { "reference": BUSYBOX } }, "resources": { "sessions": { "kv": {} } } }] }) }

fn web() -> Value { json!({ "local": { "containers": [{ "id": "container:web", "image": BUSYBOX, "command": ["httpd", "-f"], "keep": { "stop": { "signal": "KILL" } } }] } }) }

async fn stored(trial: &Checkout) -> Result<Instance, Box<dyn Error>> {
    Ok(trial.state().await?.services.instances.into_values().exactly_one().map_err(|held| format!("{} services recorded for one store", held.len()))?)
}

async fn connected(trial: &Checkout, original: &Instance) -> Result<MultiplexedConnection, Box<dyn Error>> {
    let port = recorded_port(&stored(trial).await?, PORT)?;
    let login = RedisConnectionInfo::default().set_username(LOGIN).set_password(credential(original, LOGIN, Generated::Password)?.expose_secret());
    let info = ConnectionAddr::Tcp("127.0.0.1".to_owned(), port.get()).into_connection_info()?.set_redis_settings(login);
    Ok(Client::open(info)?.get_multiplexed_async_connection().await?)
}

fn pruning(trial: &Checkout) -> io::Result<Command> {
    let mut command = trial.engine(&["prune"])?;
    command.current_dir(trial.home.path());
    Ok(command)
}

async fn pruned_by(trial: &Checkout, id: &str, volumes: Value) -> Result<Output, Box<dyn Error>> {
    let (socket, info) = (trial.home.path().join("docker.sock"), json!({ "ID": id }));
    let engine = Router::new().fallback(async move |asked: Uri| match asked.path().rsplit('/').next() {
        Some("info") => (StatusCode::OK, info.to_string()),
        Some("volumes") => (StatusCode::OK, volumes.to_string()),
        Some("networks" | "json") => (StatusCode::OK, "[]".to_owned()),
        _ => (StatusCode::NOT_FOUND, json!({ "message": "absent" }).to_string()),
    });
    let _serving = AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(&socket)?, engine).into_future()));
    let output = pruning(trial)?.env("DOCKER_HOST", format!("unix://{}", socket.display())).output().await?;
    fs_err::remove_file(&socket)?;
    Ok(output)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn prune_reports_an_unreadable_checkout_once_and_removes_its_neighbor() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let gone = Checkout::new(&docker, "gone")?;
    gone.define(&web())?;
    gone.converge().await?;
    let root = fs_err::canonicalize(gone.root.path())?;
    fs_err::remove_dir_all(&root)?;

    let home = EngineHome::User(gone.home.path());
    let unreadable = checkout(&gone.backend, gone.home.path());
    let records = home.path(Location::Checkout { project: &unreadable.name });
    fs_err::create_dir(&records)?;
    let backend = records.join(gone.backend.as_ref());
    fs_err::os::unix::fs::symlink(&backend, &backend)?;

    let removed = Box::pin(cleanup::collect(home, &CancellationToken::new())).await?;
    assert_matches!(removed.failures.as_slice(), [DeploymentError::During { source: deref!(DeploymentError::Store(StateFailure::Store(_))), .. }]);
    assert_eq!((removed.checkouts, fs_err::exists(records)?, docker.project_containers(&gone.project).await?), (vec![root], true, Vec::new()));
    Ok(())
}

#[tokio::test]
async fn prune_cleans_a_gone_checkout_on_its_own_engine_and_keeps_its_login_and_data_until_that_lists_no_volume_of_it() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "gone")?;
    trial.define(&sessions())?;
    succeeded(trial.engine(&["apply"])?.output().await?)?;
    let original = stored(&trial).await?;
    connected(&trial, &original).await?.set(KEY, WORD).await?;

    let away = TempDir::new_in(trial.root.path().with_file_name(""))?;
    fs_err::rename(trial.root.path(), away.path())?;
    let own = docker.api().info().await?.id.ok_or("the engine has no ID")?;
    succeeded(pruned_by(&trial, &unique("engine"), json!({ "Volumes": [] })).await?)?;
    assert_eq!(docker.project_containers(&trial.project).await?, [], "containers of the gone checkout, while another engine is selected");
    let Output { status, stderr, .. } = pruned_by(&trial, &own, json!({ "Volumes": [], "Warnings": ["volume driver unavailable"] })).await?;
    assert_eq!(ExitCode::try_from(status).ok(), Some(ExitCode::Unavailable), "{}", String::from_utf8_lossy(&stderr));
    fs_err::rename(away.path(), trial.root.path())?;
    succeeded(trial.engine(&["apply"])?.output().await?)?;
    assert_eq!(connected(&trial, &original).await?.get(KEY).await?.as_deref(), Some(WORD), "the returned checkout answers its former login");

    fs_err::remove_dir_all(trial.root.path())?;
    succeeded(pruning(&trial)?.output().await?)?;
    let held = docker.observe_project(&trial.project, NonZero::<usize>::MIN).await.map_err(|errors| format!("{errors:?}"))?;
    let volume = held.volumes.iter().filter(|volume| trial.project.owns(Some(&volume.labels))).exactly_one().map_err(|_| "expected the store's volume")?;
    let retained = trial.state().await?.checkout.ok_or("checkout forgotten before its last volume was removed")?;
    assert_eq!(retained.docker.map(|engine| engine.daemon), Some(own));
    docker.remove_observed_volume(volume).await?;
    succeeded(pruning(&trial)?.output().await?)?;
    assert_eq!(trial.state().await?.checkout, None, "its own engine accounts for every volume");
    Ok(())
}

#[tokio::test]
async fn prune_ends_an_expired_container_of_a_checkout_while_another_engine_is_selected() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "expired")?;
    trial.define(&json!({ "local": { "containers": [{ "id": "container:web", "image": BUSYBOX, "command": ["httpd", "-f"], "lifetime": { "expiring": { "time": "1h" } } }] } }))?;
    trial.converge().await?;
    let id = trial.running().await?.remove("web").ok_or("the expiring container never started")?;
    let home = EngineHome::User(trial.home.path());
    fs_err::create_dir_all(home.path(Location::Deadlines))?;
    fs_err::write(home.path(Location::Deadline { id: &id }), serde_json::to_vec(&Deadline { at: Timestamp::UNIX_EPOCH, accepted: 0 })?)?;
    succeeded(pruned_by(&trial, &unique("engine"), json!({ "Volumes": [] })).await?)?;
    assert_eq!(docker.project_containers(&trial.project).await?, []);
    Ok(())
}

#[tokio::test]
async fn prune_passes_by_a_checkout_that_applies_and_takes_it_once_that_ends() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let engine = docker.host().local_socket().ok_or("the engine has no local socket")?;
    let [busy, idle] = [Checkout::new(&docker, "busy")?, Checkout::new(&docker, "idle")?];
    busy.define(&sessions())?;
    idle.define(&web())?;
    succeeded(busy.engine(&["apply"])?.output().await?)?;
    succeeded(idle.engine(&["apply"])?.env("HOME", busy.home.path()).output().await?)?;
    let original = stored(&busy).await?;
    connected(&busy, &original).await?.set(KEY, WORD).await?;

    let (socket, line) = (busy.home.path().join("docker.sock"), Arc::new(Line::new(Fault::KilledBefore, 0)));
    let _silent = wire::http(&socket, engine, &line, |_, _| true)?;
    let mut apply = busy.engine(&["apply"])?.env("DOCKER_HOST", format!("unix://{}", socket.display())).spawn()?;
    assert_eq!(line.until_killed(apply.wait()).await.transpose()?, None, "the apply waits for Docker's first answer");
    let away = TempDir::new_in(busy.root.path().with_file_name(""))?;
    fs_err::rename(busy.root.path(), away.path())?;
    fs_err::remove_dir_all(idle.root.path())?;
    succeeded(pruning(&busy)?.output().await?)?;
    assert_eq!(docker.project_containers(&idle.project).await?, [], "containers of the idle checkout");
    assert_eq!(connected(&busy, &original).await?.get(KEY).await?.as_deref(), Some(WORD), "the applying checkout still serves");
    assert_eq!(apply.try_wait()?, None, "the apply outlasts the prune");
    signal_worker(&apply, Signal::KILL)?;
    apply.wait().await?;

    fs_err::rename(away.path(), busy.root.path())?;
    succeeded(pruning(&busy)?.output().await?)?;
    assert_eq!(connected(&busy, &original).await?.get(KEY).await?.as_deref(), Some(WORD), "the returned checkout still serves");
    fs_err::remove_dir_all(busy.root.path())?;
    succeeded(pruning(&busy)?.output().await?)?;
    assert_eq!(docker.project_containers(&busy.project).await?, [], "containers of the checkout whose apply ended");
    Ok(())
}

#[tokio::test]
async fn prune_takes_the_image_of_a_gone_checkout_and_leaves_the_one_another_home_built_for_the_same_backend() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let [gone, other] = [Checkout::new(&docker, "images")?, Checkout::new(&docker, "images")?];
    own(&docker, &[Object::Image(&format!("zirbana/{}*/*", gone.backend))])?;
    let built = async |trial: &Checkout, page: &str| {
        let project = checkout(&gone.backend, &fs_err::canonicalize(trial.root.path())?);
        own_project(&docker, &project.name)?;
        trial.define(&json!({ "backend": gone.backend, "apps": [site(trial, page)?] }))?;
        let mut session = session_on(trial.home.path(), &docker, true).await?;
        let up = trial.up().await?;
        session.kill().await?;
        up.lost().await?;
        Ok::<_, Box<dyn Error>>(format!("zirbana/{}/*", project.name))
    };
    let (first, second) = tokio::join!(built(&gone, "first"), built(&other, "second"));
    let images = [first?, second?];
    let held = async || {
        let listed =
            async |name: &String| docker.api().list_images(Some(ListImagesOptions { filters: Some([("reference".to_owned(), vec![name.clone()])].into()), ..ListImagesOptions::default() })).await;
        let [of_gone, of_other] = &images;
        let (left, kept) = tokio::join!(listed(of_gone), listed(of_other));
        Ok::<_, Box<dyn Error>>([left?.len(), kept?.len()])
    };
    assert_eq!(held().await?, [1; 2], "both images outlast a session process that was killed");

    fs_err::remove_dir_all(gone.root.path())?;
    succeeded(pruning(&gone)?.output().await?)?;
    assert_eq!(held().await?, [0, 1], "the image of the gone checkout, and that of the other home");
    Ok(())
}
