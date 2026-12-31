use core::future::pending;
use core::{array, assert_matches, iter};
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
use zirbana_deployment::development::cleanup::{Removed, collect};
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::state::record::Instance;
use zirbana_docker::expiry::Deadline;
use zirbana_docker_tests::Engine;
use zirbana_faults::Pause;
use zirbana_state::StateFailure;
use zirbana_valkey::PORT;

use crate::support::checkout::Checkout;
use crate::support::programs::idle_container;
use crate::support::services::{credential, recorded_port};
use crate::support::stores::{call, login};
use crate::support::{BUSYBOX, Invocation, WITHIN, succeeded, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

fn moved_away(checkout: &Checkout) -> io::Result<TempDir> {
    let away = TempDir::new_in(checkout.home.path())?;
    fs_err::rename(checkout.root.path(), away.path())?;
    Ok(away)
}

async fn pruned_beside(checkout: &Checkout, engine: Engine<'_>) -> Outcome<Output> {
    let socket = checkout.path("docker.sock");
    let _serving = engine.serve(&socket)?;
    let output = checkout.engine(&["prune", "--json"]).current_dir(checkout.home.path()).through(&socket).within(WITHIN).await?;
    fs_err::remove_file(&socket)?;
    Ok(output)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn prune_ends_deleted_and_expired_checkouts_and_passes_by_one_that_applies_has_data_or_cannot_be_read() -> Outcome {
    const LOGIN: &str = "notes_sessions";
    const KEY: &str = "notes_sessions:color";
    let busy = Checkout::new("pruned").await?;
    let (deleted, expired, stored, docker, home) = (busy.beside()?, busy.beside()?, busy.beside()?, &busy.docker, EngineHome::User(busy.home.path()));
    let declare = |checkout: &Checkout, web: Container| checkout.declare(&checkout.backend().local(local().containers(web)));
    [&busy, &deleted].into_iter().try_for_each(|checkout| declare(checkout, idle_container("web")))?;
    declare(&expired, idle_container("web").lifetime(expiring("1h")))?;
    stored.declare(&stored.backend().apps(app("notes", image(BUSYBOX)).resources("sessions", kv())))?;
    let converged: [_; 4] = tokio::join!(busy.converge(), deleted.converge(), expired.converge(), stored.converge()).into();
    converged.into_iter().collect::<Result<(), _>>()?;
    let server = async || -> Outcome<Instance> { Ok(stored.state().await?.services.instances.into_values().exactly_one().map_err(|held| format!("{} services for one store", held.len()))?) };
    let original = server().await?;
    let keys = async || -> Outcome<MultiplexedConnection> { Ok(login(recorded_port(&server().await?, PORT)?, LOGIN, credential(&original, LOGIN)?).await?) };
    call::<()>(&keys().await?, &["SET", KEY, "indigo"]).await?;
    let running = async || -> Outcome<[BTreeMap<Address, String>; 4]> {
        Ok([busy.docker.components().await?, deleted.docker.components().await?, expired.docker.components().await?, stored.docker.components().await?])
    };
    let [serving, _, mut expiring, _] = running().await?;
    let [folder_of_busy, folder_of_deleted, folder_of_stored] = [&busy, &deleted, &stored].try_map(|checkout| fs_err::canonicalize(checkout.root.path()))?;
    let id = expiring.remove(&idle_container("web").address().parse()?).ok_or("the expiring container never started")?;
    fs_err::create_dir_all(home.path(Location::Deadlines))?;
    fs_err::write(home.path(Location::Deadlines).join(&id), serde_json::to_vec(&Deadline { at: Timestamp::UNIX_EPOCH, accepted: 0 })?)?;

    let (silent, asking) = (busy.proxy()?, Pause::before(0));
    let _silence = silent.intercept(&asking.point, |_| true)?;
    let mut apply = busy.engine(&["apply"]).through(&silent.socket).start()?;
    let _unanswered = apply.paused(asking).await?;
    let away = [&busy, &stored].try_map(moved_away)?;
    fs_err::remove_dir_all(deleted.root.path())?;
    let pruned = succeeded(pruned_beside(&busy, Engine { id: &unique("engine"), .. }).await?)?;
    assert_eq!(zirbana::decoding::read::<Removed>(pruned.as_bytes())?.checkouts, [folder_of_deleted], "checkouts forgotten while one applies, one has data and another engine is selected");
    let left = [serving.clone(), BTreeMap::new(), BTreeMap::new(), BTreeMap::new()];
    assert_eq!(running().await?, left, "what runs of the checkout that applies, of the deleted and of the expired one, and of the one with data");
    apply.signal_worker(Signal::KILL).map_err(|ended| format!("the apply outlasts the prune: {ended}"))?;
    apply.ended(WITHIN).await?;

    let prune = async || Box::pin(collect(home, pending())).await;
    iter::zip([&busy, &stored], &away).try_for_each(|(checkout, away)| fs_err::rename(away.path(), checkout.root.path()))?;
    assert_eq!(prune().await?.checkouts, Vec::<PathBuf>::new(), "checkouts forgotten once their folders are back");
    assert_eq!(busy.docker.components().await?, serving, "what runs once the folder is back");
    stored.converge().await?;
    assert_eq!(call::<String>(&keys().await?, &["GET", KEY]).await?, "indigo", "the returned checkout answers its former login");

    [&busy, &stored].into_iter().try_for_each(|checkout| fs_err::remove_dir_all(checkout.root.path()))?;
    let incomplete = pruned_beside(&busy, Engine { id: &docker.daemon_id().await?, warning: "volume driver unavailable", .. }).await?;
    assert_eq!(ExitCode::try_from(incomplete.status), Ok(ExitCode::Unavailable), "{incomplete:?}");
    let unreadable = home.path(Location::Checkout { project: &checkout(&busy.backend, busy.home.path()).name });
    let record = unreadable.join(busy.backend.as_ref());
    fs_err::create_dir(&unreadable)?;
    fs_err::os::unix::fs::symlink(&record, &record)?;
    let removed = prune().await?;
    assert_eq!(
        (removed.checkouts, running().await?),
        (vec![folder_of_busy], array::repeat(BTreeMap::new())),
        "the checkout whose apply ended, beside one that cannot be read and one of which Docker lists a volume"
    );
    assert_matches!(removed.failures.as_slice(), [failure] if matches!(failure.find(), Some(StateFailure::Store(_))), "one failure for the record that cannot be read");
    assert!(fs_err::exists(&unreadable)?, "a record that cannot be read is gone");
    let observed = stored.docker.observe().await?;
    let volume = observed.volumes.iter().filter(|volume| stored.project.owns(Some(&volume.labels))).exactly_one().map_err(|_| "expected the volume of the store")?;
    docker.remove_observed_volume(volume).await?;
    assert_eq!(prune().await?.checkouts, [folder_of_stored], "checkouts forgotten without a volume left");
    Ok(())
}
