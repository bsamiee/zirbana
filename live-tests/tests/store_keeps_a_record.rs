//! The file form of the store across processes and on Docker: a second command in a process of its own waiting on the lock and reading what the
//! first wrote, and a record lost while Docker holds the part's volume refused, naming the instance and the volume (decisions 286, 455, and
//! 456). The record written at mode 0600 by rename, a missing file, and an unread record are cases of `tests/src/store.rs`.
//!
//! Each record sits under a temporary folder named `zirbana-trial-store-...`, removed when its case ends, its secrets drawn from the operating
//! system's source as a command draws them. The second command is this file's ignored case `second_command`, run by its own test binary with
//! the record's folder in `ZIRBANA_TRIAL_STORE`. The volume is `zirbana-trial-store-postgres` on the Docker the `docker` program's current
//! context names, removed before the case asserts.

use core::assert_matches;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::{env, io, thread};

use bollard::models::VolumeCreateRequest;
use bollard::query_parameters::{ListVolumesOptions, RemoveVolumeOptions};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tempfile::TempDir;
use tokio::task;
use zirbana_drivers::docker::reached;
use zirbana_store::{Lost, Part, Record, StoreError, drawn, files, updated};
use zirbana_types::{Generated, Name, Refusal};

/// The variable that hands `second_command` the engine's folder it keeps its record in.
const FOLDER: &str = "ZIRBANA_TRIAL_STORE";

/// The volume of the part `postgres`, made on Docker by the lost case alone, as `kept` names it.
const VOLUME: &str = "zirbana-trial-store-postgres";

/// The one secret of PostgreSQL and of Valkey, a password.
const PASSWORD: &[Generated] = &[Generated::Password];

/// What fails a case before it asserts.
#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// A temporary engine's folder of the case's own, and the backend its record is kept for.
fn engine() -> Result<(TempDir, Name), Untried> { Ok((tempfile::Builder::new().prefix("zirbana-trial-store-").tempdir()?, Name::try_new("zirbana-trial-store")?)) }

/// Keeps the record of `backend` with `instance` drawn from the operating system's source where the record lacks it, its volume
/// `zirbana-trial-store-<instance>`, under the volumes Docker holds.
async fn kept(folder: &Path, backend: &Name, instance: &str, volumes: BTreeSet<String>) -> Result<Record, Untried> {
    let (part, volume) = (Name::try_new(instance)?, format!("zirbana-trial-store-{instance}"));
    Ok(updated(folder, backend, move |held| drawn(held, &[Part { instance: part, volume: &volume, secrets: PASSWORD }], &volumes, UnwrapErr(SysRng)).map_err(StoreError::Lost)).await?)
}

#[tokio::test]
#[ignore = "The second command of `a_second_command_waits_on_the_lock_and_reads_what_the_first_wrote`, run by it in a process of its own"]
#[expect(clippy::disallowed_methods, reason = "The first command hands its folder to this process through its environment, which no argument of a test carries")]
async fn second_command() -> Result<(), Untried> {
    let folder = PathBuf::from(env::var_os(FOLDER).ok_or_else(|| io::Error::other(format!("no folder in `{FOLDER}`")))?);
    kept(&folder, &Name::try_new("zirbana-trial-store")?, "valkey-cache", BTreeSet::new()).await.map(drop)
}

#[tokio::test]
async fn a_second_command_waits_on_the_lock_and_reads_what_the_first_wrote() -> Result<(), Untried> {
    // How long the first command holds the lock once the second has started, long past a start of the second.
    const HELD: Duration = Duration::from_secs(2);
    let (folder, backend) = engine()?;
    let (second, started) = mpsc::channel::<io::Result<(Child, bool)>>();
    let place = folder.path().to_owned();
    let first = updated(folder.path(), &backend, move |held| {
        let spawned =
            Command::new(env::current_exe()?).args(["--exact", "second_command", "--ignored"]).env(FOLDER, &place).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().and_then(|mut child| {
                thread::sleep(HELD);
                child.try_wait().map(|exited| (child, exited.is_none()))
            });
        second.send(spawned).map_err(|mpsc::SendError(_)| io::Error::other("the case stopped reading"))?;
        drawn(held, &[Part { instance: Name::try_new("postgres").map_err(io::Error::other)?, volume: VOLUME, secrets: PASSWORD }], &BTreeSet::new(), UnwrapErr(SysRng)).map_err(StoreError::Lost)
    })
    .await?;
    let (child, waiting) = started.try_recv().map_err(io::Error::other)??;
    let Output { status, stdout, stderr } = task::spawn_blocking(move || child.wait_with_output()).await.map_err(io::Error::from)??;
    assert!(status.success(), "the second command ended with {status}: {}{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr));
    let [file, _] = files(folder.path(), &backend);
    let record = zirbana_types::read::<Record>(&fs_err::tokio::read(&file).await?)?;
    let postgres = Name::try_new("postgres")?;
    assert!(waiting, "decision 455: the second command still waited {HELD:?} into the first's hold of the lock");
    let instance = |kept: &Record| kept.instances.get(&postgres).map(serde_json::to_value).transpose();
    assert_eq!(instance(&record)?, instance(&first)?, "the second read the first's record after its write, and kept its instance");
    assert_eq!(record.instances.keys().map(AsRef::<str>::as_ref).collect::<Vec<&str>>(), ["postgres", "valkey-cache"], "each command's instance kept");
    Ok(())
}

#[tokio::test]
async fn a_record_lost_while_docker_holds_its_volume_is_refused_naming_the_instance_and_the_volume() -> Result<(), Untried> {
    let (folder, backend) = engine()?;
    let context = tokio::process::Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?;
    let host = String::from_utf8(context.stdout).map_err(io::Error::other)?;
    let docker = reached(Path::new(host.trim_end().strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, no Unix socket")))?)).map_err(io::Error::other)?;
    docker.create_volume(VolumeCreateRequest { name: Some(VOLUME.to_owned()), ..VolumeCreateRequest::default() }).await?;
    let filters = Some(HashMap::from([("name".to_owned(), vec![VOLUME.to_owned()])]));
    let listed = docker.list_volumes(Some(ListVolumesOptions { filters })).await.map(|answer| answer.volumes.into_iter().flatten().map(|volume| volume.name).collect());
    let refused = match listed {
        Ok(volumes) => Ok(kept(folder.path(), &backend, "postgres", volumes).await),
        Err(source) => Err(source),
    };
    docker.remove_volume(VOLUME, None::<RemoveVolumeOptions>).await?;
    let [file, _] = files(folder.path(), &backend);
    let refused = refused?;
    let want = Lost { instance: Name::try_new("postgres")?, volume: VOLUME.to_owned() };
    assert_matches!(&refused, Err(Untried::Store(StoreError::Lost(lost))) if lost.iter().eq([&want]), "decision 456, naming the instance and its volume");
    assert!(!fs_err::tokio::try_exists(&file).await?, "a refused change writes no record");
    Ok(())
}
