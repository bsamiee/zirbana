//! The file form of the store on this computer's own file system and Docker: a backend's record written at mode 0600 by rename and read back,
//! a missing file read as the empty record, a second command in a process of its own waiting on the lock and reading what the first wrote,
//! and a record lost while Docker holds the part's volume refused, naming the instance and the volume (decisions 286, 366, 455, and 456).
//!
//! Each record sits under a temporary folder named `zirbana-trial-store-...`, removed when its case ends, its secrets drawn from the operating
//! system's source as a command draws them. The second command is this file's ignored case `second_command`, run by its own test binary with
//! the record's folder in `ZIRBANA_TRIAL_STORE`. The volume is `zirbana-trial-store-postgres` on the Docker the `docker` program's current
//! context names, removed before the case asserts.

use core::assert_matches;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::{env, io, thread};

use bollard::models::VolumeCreateRequest;
use bollard::query_parameters::{ListVolumesOptions, RemoveVolumeOptions};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::ExposeSecret;
use serde_json::Value;
use tempfile::TempDir;
use tokio::task;
use zirbana_drivers::docker::reached;
use zirbana_store::{Lost, Part, Record, StoreError, decoded, drawn, files, updated};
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

/// The record file as the next command reads it, its permission bits, and its inode.
async fn read(file: &Path) -> Result<(Record, u32, u64), Untried> {
    let metadata = fs_err::tokio::metadata(file).await?;
    Ok((decoded(&fs_err::tokio::read(file).await?)?, metadata.permissions().mode() & 0o777, metadata.ino()))
}

/// A record as the JSON it is written as, the one form in which two records compare.
fn json(record: &Record) -> Result<Value, Untried> { Ok(serde_json::to_value(record)?) }

#[tokio::test]
async fn a_record_is_written_at_mode_0600_by_rename_and_read_back() -> Result<(), Untried> {
    let (folder, backend) = engine()?;
    let [file, lock] = files(folder.path(), &backend);
    let written = kept(folder.path(), &backend, "postgres", BTreeSet::new()).await?;
    let (first, mode, before) = read(&file).await?;
    let password = written.instances.get(&Name::try_new("postgres")?).and_then(|instance| instance.secrets.get(&Generated::Password)).map(ExposeSecret::expose_secret);
    assert!(password.is_some_and(|secret| secret.len() == 32 && secret.bytes().all(|byte| byte.is_ascii_alphanumeric())), "decision 286: {}", json(&written)?);
    assert_eq!((json(&first)?, mode), (json(&written)?, 0o600), "decisions 366 and 455: the record as written, at mode 0600");
    let again = updated(folder.path(), &backend, |held| Ok(held.clone())).await?;
    let (second, _, after) = read(&file).await?;
    let store = folder.path().join("store");
    let listed = task::spawn_blocking(move || fs_err::read_dir(store)?.map(|entry| entry.map(|entry| entry.path())).collect::<io::Result<BTreeSet<_>>>()).await.map_err(io::Error::from)??;
    assert_eq!((json(&again)?, json(&second)?), (json(&written)?, json(&written)?), "a second command reads the record the first wrote, and writes it whole");
    assert_ne!(before, after, "decision 455: written by rename, a new file in place of the old");
    assert_eq!(listed, BTreeSet::from([file, lock]), "the record and its lock alone, with no staged file left");
    Ok(())
}

#[tokio::test]
async fn a_missing_file_reads_as_the_empty_record() -> Result<(), Untried> {
    let (folder, backend) = engine()?;
    assert_eq!(json(&updated(folder.path(), &backend, |held| Ok(held.clone())).await?)?, json(&Record::default())?, "a backend no command kept a record of");
    Ok(())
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
    let (record, _, _) = read(&file).await?;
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
