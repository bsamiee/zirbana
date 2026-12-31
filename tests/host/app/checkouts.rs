use core::assert_matches;
use core::future::pending;
use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::process::Output;

use itertools::Itertools;
use jiff::Timestamp;
use redis::aio::MultiplexedConnection;
use rustix::process::Signal;
use sysexits::ExitCode;
use tempfile::TempDir;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Container, app, expiring, image, kv, local};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::development::cleanup::{Removed, collect};
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::state::record::Instance;
use zirbana_docker::expiry::Deadline;
use zirbana_docker_tests::Engine;
use zirbana_faults::{Fault, wire};
use zirbana_placement::catalog::Generated;
use zirbana_state::StateFailure;
use zirbana_valkey::PORT;

use crate::support::checkout::Checkout;
use crate::support::programs::idle_container;
use crate::support::services::{credential, recorded_port};
use crate::support::stores::{call, login};
use crate::support::{BUSYBOX, Invocation, WITHIN, signal_worker, succeeded, unique};

// --- [VALUES] --------------------------------------------------------------------------

const LOGIN: &str = "notes_sessions";

const KEY: &str = "notes_sessions:color";

const WORD: &str = "indigo";

// --- [FIXTURES] ------------------------------------------------------------------------

async fn stored(trial: &Checkout) -> Outcome<Instance> {
    Ok(trial.state().await?.services.instances.into_values().exactly_one().map_err(|held| format!("{} services recorded for one store", held.len()))?)
}

async fn connected(trial: &Checkout, original: &Instance) -> Outcome<MultiplexedConnection> {
    Ok(login(recorded_port(&stored(trial).await?, PORT)?, LOGIN, credential(original, LOGIN, Generated::Password)?).await?)
}

fn moved_away(trial: &Checkout) -> io::Result<TempDir> {
    let away = TempDir::new_in(trial.home.path())?;
    fs_err::rename(trial.root.path(), away.path())?;
    Ok(away)
}

async fn pruned_beside(trial: &Checkout, engine: Engine<'_>) -> Outcome<Output> {
    let socket = trial.path("docker.sock");
    let _serving = engine.serve(&socket)?;
    let output = trial.engine(&["prune", "--json"]).current_dir(trial.home.path()).through(&socket).within(WITHIN).await?;
    fs_err::remove_file(&socket)?;
    Ok(output)
}

fn forgotten(output: Output) -> Outcome<Vec<PathBuf>> { Ok(zirbana::decoding::read::<Removed>(succeeded(output)?.as_bytes())?.checkouts) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_checkout_without_its_folder_keeps_its_data_and_logins_until_its_own_docker_lists_no_volume_of_it() -> Outcome {
    let trial = Checkout::new("away").await?;
    trial.declare(&trial.backend().apps(app("notes", image(BUSYBOX)).resources("sessions", kv())))?;
    trial.converge().await?;
    let folder = fs_err::canonicalize(trial.root.path())?;
    let original = stored(&trial).await?;
    call::<()>(&connected(&trial, &original).await?, &["SET", KEY, WORD]).await?;

    let away = moved_away(&trial)?;
    assert_eq!(forgotten(pruned_beside(&trial, Engine { id: &unique("engine"), .. }).await?)?, Vec::<PathBuf>::new(), "checkouts forgotten while another engine is selected");
    assert_eq!(trial.docker.summaries().await?, [], "containers of the checkout on its own engine");
    fs_err::rename(away.path(), trial.root.path())?;
    trial.converge().await?;
    assert_eq!(call::<String>(&connected(&trial, &original).await?, &["GET", KEY]).await?, WORD, "the returned checkout answers its former login");

    fs_err::remove_dir_all(trial.root.path())?;
    let own = trial.docker.daemon_id().await?;
    let incomplete = pruned_beside(&trial, Engine { id: &own, warning: "volume driver unavailable", .. }).await?;
    assert_eq!(ExitCode::try_from(incomplete.status), Ok(ExitCode::Unavailable), "{incomplete:?}");
    let prune = async || -> Outcome<Vec<PathBuf>> { Ok(trial.engine(&["prune"]).current_dir(trial.home.path()).answer::<Removed>().await?.checkouts) };
    assert_eq!(prune().await?, Vec::<PathBuf>::new(), "checkouts forgotten while Docker lists a volume of theirs");
    let observed = trial.docker.observe().await?;
    let volume = observed.volumes.iter().filter(|volume| trial.project.owns(Some(&volume.labels))).exactly_one().map_err(|_| "expected the volume of the store")?;
    trial.docker.remove_observed_volume(volume).await?;
    assert_eq!(prune().await?, [folder], "checkouts forgotten without a volume left");
    Ok(())
}

#[tokio::test]
async fn prune_ends_deleted_and_expired_checkouts_and_passes_by_one_that_applies_or_cannot_be_read() -> Outcome {
    let busy = Checkout::new("pruned").await?;
    let (deleted, expired, docker) = (busy.beside()?, busy.beside()?, &busy.docker);
    let declare = |checkout: &Checkout, web: Container| checkout.declare(&checkout.backend().local(local().containers(web)));
    [&busy, &deleted].into_iter().try_for_each(|checkout| declare(checkout, idle_container("web")))?;
    declare(&expired, idle_container("web").lifetime(expiring("1h")))?;
    let converged: [_; 3] = tokio::join!(busy.converge(), deleted.converge(), expired.converge()).into();
    converged.into_iter().collect::<Result<(), _>>()?;
    let running = async || -> Outcome<[BTreeMap<Address, String>; 3]> { Ok([busy.docker.components().await?, deleted.docker.components().await?, expired.docker.components().await?]) };
    let [serving, _, mut expiring] = running().await?;
    let [folder_of_busy, folder_of_deleted] = [fs_err::canonicalize(busy.root.path())?, fs_err::canonicalize(deleted.root.path())?];
    let home = EngineHome::User(busy.home.path());
    let id = expiring.remove(&idle_container("web").address().parse()?).ok_or("the expiring container never started")?;
    fs_err::create_dir_all(home.path(Location::Deadlines))?;
    fs_err::write(home.path(Location::Deadlines).join(&id), serde_json::to_vec(&Deadline { at: Timestamp::UNIX_EPOCH, accepted: 0 })?)?;

    let (silent, point) = (busy.path("silent.sock"), Fault::CrashBefore.at(0));
    let _silent = wire::http(&silent, busy.socket()?, &point, |_, _| true)?;
    let mut apply = busy.engine(&["apply"]).through(&silent).spawn()?;
    assert_eq!(point.run(apply.wait()).await.transpose()?, None, "the apply waits for the first answer of Docker");
    let away = moved_away(&busy)?;
    fs_err::remove_dir_all(deleted.root.path())?;
    let removed = forgotten(pruned_beside(&busy, Engine { id: &unique("engine"), .. }).await?)?;
    assert_eq!(removed, [folder_of_deleted], "checkouts forgotten while one applies and another engine is selected");
    assert_eq!(running().await?, [serving.clone(), BTreeMap::new(), BTreeMap::new()], "what runs of the checkout that applies, of the deleted and of the expired one");
    assert_eq!(apply.try_wait()?, None, "the apply outlasts the prune");
    signal_worker(apply.id(), Signal::KILL)?;
    apply.wait().await?;

    let prune = async || Box::pin(collect(home, pending::<()>())).await.map(|(removed, _)| removed);
    fs_err::rename(away.path(), busy.root.path())?;
    assert_eq!(prune().await?.checkouts, Vec::<PathBuf>::new(), "checkouts forgotten once the folder is back");
    assert_eq!(busy.docker.components().await?, serving, "what runs once the folder is back");
    fs_err::remove_dir_all(busy.root.path())?;
    let unreadable = home.path(Location::Checkout { project: &checkout(&busy.backend, busy.home.path()).name });
    let record = unreadable.join(busy.backend.as_ref());
    fs_err::create_dir(&unreadable)?;
    fs_err::os::unix::fs::symlink(&record, &record)?;
    let removed = prune().await?;
    assert_eq!((removed.checkouts, docker.summaries().await?), (vec![folder_of_busy], Vec::new()), "the checkout whose apply ended, beside one that cannot be read");
    assert_matches!(removed.failures.as_slice(), [DeploymentError::During { source: deref!(DeploymentError::Store(StateFailure::Store(_))), .. }], "one failure for the record that cannot be read");
    assert!(fs_err::exists(&unreadable)?, "a record that cannot be read is gone");
    Ok(())
}
