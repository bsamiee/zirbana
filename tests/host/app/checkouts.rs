use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::process::Output;

use axum::Router;
use axum::http::{StatusCode, Uri};
use itertools::Itertools;
use jiff::Timestamp;
use redis::aio::MultiplexedConnection;
use rustix::process::Signal;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::development::cleanup::{Removed, collect};
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::state::record::Instance;
use zirbana_docker::expiry::Deadline;
use zirbana_faults::{Fault, wire};
use zirbana_placement::catalog::Generated;
use zirbana_state::StateFailure;
use zirbana_valkey::PORT;

use crate::support::checkout::{Checkout, with};
use crate::support::endpoint::local_docker;
use crate::support::services::{credential, recorded_port};
use crate::support::stores::{call, login};
use crate::support::{BUSYBOX, signal_worker, succeeded, unique};

// --- [VALUES] --------------------------------------------------------------------------

const LOGIN: &str = "notes_sessions";

const KEY: &str = "notes_sessions:color";

const WORD: &str = "indigo";

// --- [FIXTURES] ------------------------------------------------------------------------

fn web(fields: &Value) -> Value { json!({ "local": { "containers": [with(json!({ "id": "container:web", "image": BUSYBOX, "command": ["httpd", "-f"] }), fields)] } }) }

async fn stored(trial: &Checkout) -> Result<Instance, Box<dyn Error>> {
    Ok(trial.state().await?.services.instances.into_values().exactly_one().map_err(|held| format!("{} services recorded for one store", held.len()))?)
}

async fn connected(trial: &Checkout, original: &Instance) -> Result<MultiplexedConnection, Box<dyn Error>> {
    Ok(login(recorded_port(&stored(trial).await?, PORT)?, LOGIN, credential(original, LOGIN, Generated::Password)?).await?)
}

fn moved_away(trial: &Checkout) -> io::Result<TempDir> {
    let away = TempDir::new_in(trial.home.path())?;
    fs_err::rename(trial.root.path(), away.path())?;
    Ok(away)
}

fn read(output: Output) -> Result<Removed, Box<dyn Error>> { Ok(zirbana::decoding::read(succeeded(output)?.as_bytes())?) }

async fn pruned_beside(trial: &Checkout, id: &str, volumes: Value) -> Result<Output, Box<dyn Error>> {
    let (socket, info) = (trial.home.path().join("docker.sock"), json!({ "ID": id }));
    let engine = Router::new().fallback(async move |asked: Uri| match asked.path().rsplit('/').next() {
        Some("info") => (StatusCode::OK, info.to_string()),
        Some("volumes") => (StatusCode::OK, volumes.to_string()),
        Some("networks" | "json") => (StatusCode::OK, "[]".to_owned()),
        _ => (StatusCode::NOT_FOUND, json!({ "message": "absent" }).to_string()),
    });
    let _serving = AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(&socket)?, engine).into_future()));
    let output = trial.engine(&["prune", "--json"])?.current_dir(trial.home.path()).env("DOCKER_HOST", format!("unix://{}", socket.display())).output().await?;
    fs_err::remove_file(&socket)?;
    Ok(output)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_checkout_without_its_folder_keeps_its_data_and_logins_until_its_own_docker_lists_no_volume_of_it() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "away")?;
    trial.define(&json!({ "apps": [{ "id": "app:notes", "source": { "image": { "reference": BUSYBOX } }, "resources": { "sessions": { "kv": {} } } }] }))?;
    trial.converge().await?;
    let folder = fs_err::canonicalize(trial.root.path())?;
    let original = stored(&trial).await?;
    call::<()>(&connected(&trial, &original).await?, &["SET", KEY, WORD]).await?;

    let away = moved_away(&trial)?;
    let elsewhere = read(pruned_beside(&trial, &unique("engine"), json!({ "Volumes": [] })).await?)?;
    assert_eq!(elsewhere.checkouts, Vec::<PathBuf>::new(), "checkouts forgotten while another engine is selected");
    assert_eq!(docker.project_containers(&trial.project).await?, [], "containers of the checkout on its own engine");
    fs_err::rename(away.path(), trial.root.path())?;
    trial.converge().await?;
    assert_eq!(call::<String>(&connected(&trial, &original).await?, &["GET", KEY]).await?, WORD, "the returned checkout answers its former login");

    fs_err::remove_dir_all(trial.root.path())?;
    let own = docker.api().info().await?.id.ok_or("the engine has no ID")?;
    let incomplete = pruned_beside(&trial, &own, json!({ "Volumes": [], "Warnings": ["volume driver unavailable"] })).await?;
    assert_eq!(ExitCode::try_from(incomplete.status), Ok(ExitCode::Unavailable), "{incomplete:?}");
    let prune = async || Ok::<_, Box<dyn Error>>(read(trial.engine(&["prune", "--json"])?.current_dir(trial.home.path()).output().await?)?.checkouts);
    assert_eq!(prune().await?, Vec::<PathBuf>::new(), "checkouts forgotten while Docker lists a volume of theirs");
    let observed = docker.observe_project(&trial.project, NonZero::<usize>::MIN).await.map_err(|failures| format!("{failures:?}"))?;
    let volume = observed.volumes.iter().filter(|volume| trial.project.owns(Some(&volume.labels))).exactly_one().map_err(|_| "expected the volume of the store")?;
    docker.remove_observed_volume(volume).await?;
    assert_eq!(prune().await?, [folder], "checkouts forgotten without a volume left");
    Ok(())
}

#[tokio::test]
async fn prune_ends_deleted_and_expired_checkouts_and_passes_by_one_that_applies_or_cannot_be_read() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let busy = Checkout::new(&docker, "pruned")?;
    let (deleted, expired) = (busy.beside()?, busy.beside()?);
    let keep = json!({ "stop": { "signal": "KILL" } });
    [&busy, &deleted].into_iter().try_for_each(|checkout| checkout.define(&web(&json!({ "keep": keep }))))?;
    expired.define(&web(&json!({ "keep": keep, "lifetime": { "expiring": { "time": "1h" } } })))?;
    let converged: [_; 3] = tokio::join!(busy.converge(), deleted.converge(), expired.converge()).into();
    converged.into_iter().collect::<Result<(), _>>()?;
    let running = async || Ok::<_, Box<dyn Error>>([busy.components().await?, deleted.components().await?, expired.components().await?]);
    let [serving, _, mut expiring] = running().await?;
    let [folder_of_busy, folder_of_deleted] = [fs_err::canonicalize(busy.root.path())?, fs_err::canonicalize(deleted.root.path())?];
    let home = EngineHome::User(busy.home.path());
    let id = expiring.remove("container:web").ok_or("the expiring container never started")?;
    fs_err::create_dir_all(home.path(Location::Deadlines))?;
    fs_err::write(home.path(Location::Deadlines).join(&id), serde_json::to_vec(&Deadline { at: Timestamp::UNIX_EPOCH, accepted: 0 })?)?;

    let (silent, point) = (busy.home.path().join("silent.sock"), Fault::CrashBefore.at(0));
    let _silent = wire::http(&silent, docker.host().local_socket().ok_or("the engine has no local socket")?, &point, |_, _| true)?;
    let mut apply = busy.engine(&["apply"])?.env("DOCKER_HOST", format!("unix://{}", silent.display())).spawn()?;
    assert_eq!(point.run(apply.wait()).await.transpose()?, None, "the apply waits for the first answer of Docker");
    let away = moved_away(&busy)?;
    fs_err::remove_dir_all(deleted.root.path())?;
    let removed = read(pruned_beside(&busy, &unique("engine"), json!({ "Volumes": [] })).await?)?;
    assert_eq!(removed.checkouts, [folder_of_deleted], "checkouts forgotten while one applies and another engine is selected");
    assert_eq!(running().await?, [serving.clone(), BTreeMap::new(), BTreeMap::new()], "what runs of the checkout that applies, of the deleted and of the expired one");
    assert_eq!(apply.try_wait()?, None, "the apply outlasts the prune");
    signal_worker(&apply, Signal::KILL)?;
    apply.wait().await?;

    let prune = async || Box::pin(collect(home, &CancellationToken::new())).await;
    fs_err::rename(away.path(), busy.root.path())?;
    assert_eq!(prune().await?.checkouts, Vec::<PathBuf>::new(), "checkouts forgotten once the folder is back");
    assert_eq!(busy.components().await?, serving, "what runs once the folder is back");
    fs_err::remove_dir_all(busy.root.path())?;
    let unreadable = home.path(Location::Checkout { project: &checkout(&busy.backend, busy.home.path()).name });
    let record = unreadable.join(busy.backend.as_ref());
    fs_err::create_dir(&unreadable)?;
    fs_err::os::unix::fs::symlink(&record, &record)?;
    let removed = prune().await?;
    assert_eq!((removed.checkouts, docker.project_containers(&busy.project).await?), (vec![folder_of_busy], Vec::new()), "the checkout whose apply ended, beside one that cannot be read");
    assert_matches!(removed.failures.as_slice(), [DeploymentError::During { source: deref!(DeploymentError::Store(StateFailure::Store(_))), .. }], "one failure for the record that cannot be read");
    assert!(fs_err::exists(&unreadable)?, "a record that cannot be read is gone");
    Ok(())
}
