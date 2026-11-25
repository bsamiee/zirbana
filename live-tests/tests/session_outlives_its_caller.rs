//! Trial [03] of `docs/ARCHITECTURE.md` section 09.
//!
//! Its first half: `zirbana session attach` in a process group of its own holds its runner's label, the case labels a container, a network, and a
//! volume with it, the group is killed by `SIGKILL`, and the session process, outside that group, removes all three 10 seconds after the
//! connection closed and within 15 (decisions 244 to 248), leaving the objects of another label and of another engine's version, then exits 60
//! seconds after that removal ended with its socket file removed (decision 247, open row 159).
//!
//! Its second half: the session process is killed before the caller's group, so nothing removes the three objects a session label and this
//! engine's version label hold, and `zirbana tend` removes them, since that version's socket refuses a connect (decisions 248 and 252).
//!
//! The engine runs under a home of its own in the system's temporary folder, whose `.zirbana` holds the session's lock, socket, and log, and
//! whose engine endpoint is a link to the socket of the `docker` program's current context, a Lima guest's on a Mac. The case builds the engine
//! through Cargo and reads the executable from Cargo's messages, since `CARGO_BIN_EXE_zirbana`, which `assert_cmd`'s `cargo_bin_cmd!` reads,
//! is set only for the tests of the package that holds the binary. Every Docker object is named `zirbana-trial-session...` and removed by that
//! name on every path out, and the first half waits for the session process to exit before its home is removed. A sweep reads every object of
//! every session on this Docker, so the second half runs `tend` only where Docker holds no object a sweep reads but its own.

use core::time::Duration;
use std::collections::HashMap;
use std::fs::TryLockError;
use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use bollard::Docker;
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, NetworkCreateRequest, VolumeCreateRequest};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions, RemoveVolumeOptions};
use cargo_metadata::Message;
use cargo_metadata::camino::Utf8PathBuf;
use futures::TryStreamExt as _;
use rustix::process::{Pid, Signal, kill_process, kill_process_group};
use serde::Deserialize;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{self, Instant};
use zirbana_drivers::docker::reached;
use zirbana_planner::access::endpoint;
use zirbana_planner::docker::{ENGINE, SESSION};
use zirbana_planner::tend::listed;
use zirbana_types::Os;

/// The answer `attach` prints to its hold, whose result is the label it holds.
#[derive(Debug, Deserialize)]
struct Answer {
    result: String,
}

/// What the case fails at before it asserts.
#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error(transparent)]
    Docker(#[from] Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Answer(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("Docker holds objects a sweep reads that are not this case's, which `tend` would judge: {0:?}")]
    Foreign(Vec<String>),
}

/// A failure naming what ran and what it wrote to its error stream.
fn failed(what: &str, output: &Output) -> io::Error { io::Error::other(format!("{what} ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))) }

/// The engine as Cargo builds it for this workspace's tests, beside the socket of the daemon the `docker` program reaches.
async fn engine() -> io::Result<(Utf8PathBuf, PathBuf)> {
    let context = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?;
    context.status.success().ok_or_else(|| failed("docker context inspect", &context))?;
    let host = str::from_utf8(&context.stdout).map_err(io::Error::other)?.trim_end();
    let socket = PathBuf::from(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?);
    let cargo =
        Command::new(env!("CARGO")).args(["build", "--package", "zirbana-cli", "--message-format", "json-render-diagnostics"]).current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/..")).output().await?;
    cargo.status.success().ok_or_else(|| failed("cargo build of the engine", &cargo))?;
    let built = Message::parse_stream(cargo.stdout.as_slice()).map(|message| {
        message.map(|message| match message {
            Message::CompilerArtifact(artifact) if artifact.target.name == "zirbana" => artifact.executable,
            _ => None,
        })
    });
    let engine = built.collect::<io::Result<Vec<_>>>()?.into_iter().flatten().next_back().ok_or_else(|| io::Error::other("cargo named no engine it built"))?;
    Ok((engine, socket))
}

/// A home of its own whose engine folder's endpoint links to `socket`, and that folder.
async fn home(socket: &Path) -> io::Result<(TempDir, PathBuf)> {
    let home = TempDir::new()?;
    let folder = home.path().join(".zirbana");
    let system = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let endpoint = endpoint(system, &folder);
    if let Some(parent) = endpoint.parent().filter(|_| endpoint.starts_with(&folder)) {
        fs_err::tokio::create_dir_all(parent).await?;
        fs_err::tokio::symlink(socket, &endpoint).await?;
    }
    Ok((home, folder))
}

/// `attach` under a home, in a process group of its own, and the label it printed.
async fn attached(engine: &Utf8PathBuf, home: &Path) -> Result<(Child, String), Untried> {
    let mut attach = Command::new(engine.as_std_path())
        .args(["session", "attach"])
        .env("HOME", home)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut line = String::new();
    BufReader::new(attach.stdout.take().ok_or_else(|| io::Error::other("attach has no stdout"))?).read_line(&mut line).await?;
    let Answer { result: label } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&line))?;
    Ok((attach, label))
}

/// A container, network, and volume of this name, each holding these labels (decision 248), the container with an anonymous volume, whose name
/// it gives.
async fn made(docker: &Docker, name: &str, labels: &HashMap<String, String>) -> Result<Option<String>, Error> {
    /// An image pinned by digest, which runs `sleep`.
    const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
    docker.create_image(Some(CreateImageOptions { from_image: Some(BASE.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
    docker.create_network(NetworkCreateRequest { name: name.to_owned(), labels: Some(labels.clone()), ..NetworkCreateRequest::default() }).await?;
    docker.create_volume(VolumeCreateRequest { name: Some(name.to_owned()), labels: Some(labels.clone()), ..VolumeCreateRequest::default() }).await?;
    let body = ContainerCreateBody {
        image: Some(BASE.to_owned()),
        cmd: Some(vec!["sleep".to_owned(), "600".to_owned()]),
        labels: Some(labels.clone()),
        volumes: Some(vec!["/anonymous".to_owned()]),
        ..ContainerCreateBody::default()
    };
    docker.create_container(Some(CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() }), body).await?;
    docker.start_container(name, None).await?;
    let mounts = docker.inspect_container(name, None).await?.mounts.unwrap_or_default();
    Ok(mounts.into_iter().find(|mount| mount.destination.as_deref() == Some("/anonymous")).and_then(|mount| mount.name))
}

/// Removes the container, network, and volume of this name, each gone already where Docker answers 404.
async fn cleared(docker: &Docker, name: &str) -> Result<(), Error> {
    let missing = |removal: Result<(), Error>| match removal {
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        removal => removal,
    };
    missing(docker.remove_container(name, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await)?;
    missing(docker.remove_network(name).await)?;
    missing(docker.remove_volume(name, None::<RemoveVolumeOptions>).await)
}

/// Whether Docker holds an object of this name under each kind: container, network, volume.
async fn held(docker: &Docker, name: &str) -> Result<[bool; 3], Error> {
    let found = |found: Result<(), Error>| match found {
        Ok(()) => Ok(true),
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(false),
        Err(error) => Err(error),
    };
    Ok([found(docker.inspect_container(name, None).await.map(drop))?, found(docker.inspect_network(name, None).await.map(drop))?, found(docker.inspect_volume(name).await.map(drop))?])
}

#[tokio::test]
async fn session_removes_a_killed_callers_objects_and_then_exits() -> Result<(), Untried> {
    const NAME: &str = "zirbana-trial-session";
    /// Beside the label's own objects, one of another label and one of the label under another engine's version, which stay (decision 248).
    const OTHERS: [&str; 2] = ["zirbana-trial-session-other-label", "zirbana-trial-session-other-engine"];
    /// The instant something first holds, read every `step` until `limit` after `from`, or none.
    async fn first(from: Instant, step: Duration, limit: Duration, mut holds: impl AsyncFnMut() -> Result<bool, Untried>) -> Result<Option<Duration>, Untried> {
        loop {
            let (held, at) = (holds().await?, from.elapsed());
            match (held, at > limit) {
                (true, _) => break Ok(Some(at)),
                (false, true) => break Ok(None),
                (false, false) => time::sleep(step).await,
            }
        }
    }
    let (engine, socket) = engine().await?;
    let (home, folder) = home(&socket).await?;
    let docker = reached(&socket)?;
    cleared(&docker, NAME).await?;
    for other in OTHERS {
        cleared(&docker, other).await?;
    }
    let run = async {
        let (mut attach, label) = attached(&engine, home.path()).await?;
        let anonymous = made(&docker, NAME, &HashMap::from([(SESSION.to_owned(), label.clone()), (ENGINE.to_owned(), env!("CARGO_PKG_VERSION").to_owned())])).await?;
        made(&docker, OTHERS[0], &HashMap::from([(SESSION.to_owned(), format!("{label}-other")), (ENGINE.to_owned(), env!("CARGO_PKG_VERSION").to_owned())])).await?;
        made(&docker, OTHERS[1], &HashMap::from([(SESSION.to_owned(), label), (ENGINE.to_owned(), "0.0.1-trial".to_owned())])).await?;
        let before = held(&docker, NAME).await?;
        let group = attach.id().ok_or_else(|| io::Error::other("attach ended before its kill")).and_then(|id| i32::try_from(id).map_err(io::Error::other))?;
        kill_process_group(Pid::from_raw(group).ok_or_else(|| io::Error::other("attach has no process id"))?, Signal::KILL).map_err(io::Error::from)?;
        let killed = Instant::now();
        let status = attach.wait().await?;
        let gone = first(killed, Duration::from_millis(250), Duration::from_secs(20), async || Ok(held(&docker, NAME).await? == [false; 3])).await?;
        let lock = folder.join(format!("session/{}.lock", env!("CARGO_PKG_VERSION")));
        // The lock can be taken once the session process that held it exited.
        let free = async || match fs_err::tokio::File::open(&lock).await?.into_std().await.try_lock() {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(error)) => Err(Untried::Io(error)),
        };
        let exited = first(killed, Duration::from_secs(1), Duration::from_secs(100), free).await?;
        let listening = fs_err::tokio::try_exists(folder.join(format!("session/{}.sock", env!("CARGO_PKG_VERSION")))).await?;
        let unmounted = match anonymous {
            Some(volume) => match docker.inspect_volume(&volume).await {
                Ok(_) => false,
                Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => true,
                Err(error) => return Err(error.into()),
            },
            None => false,
        };
        Ok::<_, Untried>((before, status, gone, exited, [held(&docker, OTHERS[0]).await?, held(&docker, OTHERS[1]).await?], listening, unmounted))
    }
    .await;
    let (removed, log) = (cleared(&docker, NAME).await, fs_err::tokio::read_to_string(folder.join("logs/session.log")).await);
    let others = (cleared(&docker, OTHERS[0]).await, cleared(&docker, OTHERS[1]).await);
    let (before, status, gone, exited, kept, listening, unmounted) = run?;
    removed?;
    others.0?;
    others.1?;
    let log = log?;
    let shown = |at: Option<Duration>| at.map_or_else(|| "never within its limit".to_owned(), |at| format!("{:.2} s", at.as_secs_f64()));
    let measured = format!("objects gone {} after the kill, the session process exited {} after it, its log: ", shown(gone), shown(exited));
    assert_eq!(before, [true; 3], "the container, network, and volume held the label before the kill");
    assert_eq!(status.signal(), Some(9), "`attach` ended by the group's SIGKILL");
    assert!(gone.is_some_and(|gone| (Duration::from_secs(10)..=Duration::from_secs(15)).contains(&gone)), "decisions 247 and 248: {measured}{log}");
    assert!(exited.is_some_and(|exited| (Duration::from_secs(70)..=Duration::from_secs(90)).contains(&exited)), "decision 247: {measured}{log}");
    assert_eq!(kept, [[true; 3]; 2], "decision 248: the objects of another label and of another engine's version stay");
    assert!(unmounted, "decision 248: the container went with its anonymous volume");
    assert!(!listening, "open row 159: the idle session process removed its socket file before it exited, so a later `attach` starts its own");
    Ok(())
}

#[tokio::test]
async fn tend_removes_what_a_killed_session_process_left() -> Result<(), Untried> {
    const NAME: &str = "zirbana-trial-session-tend";
    let (engine, socket) = engine().await?;
    let (home, folder) = home(&socket).await?;
    let docker = reached(&socket)?;
    cleared(&docker, NAME).await?;
    // Every object a sweep reads by its labels, by name, past this case's own.
    let mut foreign = Vec::new();
    for filter in listed() {
        let containers =
            docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(HashMap::from([("label".to_owned(), vec![filter])])), ..ListContainersOptions::default() })).await?;
        foreign.extend(containers.into_iter().flat_map(|container| container.names.unwrap_or_default()));
    }
    let session = Some(HashMap::from([("label".to_owned(), vec![SESSION.to_owned()])]));
    foreign.extend(docker.list_networks(Some(ListNetworksOptions { filters: session.clone() })).await?.into_iter().filter_map(|network| network.name));
    foreign.extend(docker.list_volumes(Some(ListVolumesOptions { filters: session })).await?.volumes.into_iter().flatten().map(|volume| volume.name));
    foreign.retain(|name| name.trim_start_matches('/') != NAME);
    if !foreign.is_empty() {
        return Err(Untried::Foreign(foreign));
    }
    let run = async {
        let (mut attach, label) = attached(&engine, home.path()).await?;
        let anonymous = made(&docker, NAME, &HashMap::from([(SESSION.to_owned(), label), (ENGINE.to_owned(), env!("CARGO_PKG_VERSION").to_owned())])).await?;
        // The session process holds its lock, which `lsof` names it by.
        let lock = folder.join(format!("session/{}.lock", env!("CARGO_PKG_VERSION")));
        let holder = Command::new("lsof").arg("-t").arg(&lock).output().await?;
        holder.status.success().ok_or_else(|| failed("lsof of the session's lock", &holder))?;
        let serve = str::from_utf8(&holder.stdout).map_err(io::Error::other)?.trim().parse::<i32>().map_err(io::Error::other)?;
        kill_process(Pid::from_raw(serve).ok_or_else(|| io::Error::other("the session process has no id"))?, Signal::KILL).map_err(io::Error::from)?;
        let group = attach.id().ok_or_else(|| io::Error::other("attach ended before its kill")).and_then(|id| i32::try_from(id).map_err(io::Error::other))?;
        kill_process_group(Pid::from_raw(group).ok_or_else(|| io::Error::other("attach has no process id"))?, Signal::KILL).map_err(io::Error::from)?;
        attach.wait().await?;
        // Past the 10 seconds after which a living session process would have removed them (decision 247).
        time::sleep(Duration::from_secs(12)).await;
        let left = held(&docker, NAME).await?;
        let tended = Command::new(engine.as_std_path()).arg("tend").env("HOME", home.path()).output().await?;
        let unmounted = match anonymous {
            Some(volume) => match docker.inspect_volume(&volume).await {
                Ok(_) => false,
                Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => true,
                Err(error) => return Err(error.into()),
            },
            None => false,
        };
        Ok::<_, Untried>((left, tended, held(&docker, NAME).await?, unmounted))
    }
    .await;
    let removed = cleared(&docker, NAME).await;
    let (left, tended, after, unmounted) = run?;
    removed?;
    assert!(unmounted, "decision 252: `tend` removed the container with its anonymous volume");
    assert_eq!(left, [true; 3], "the killed session process removed nothing of the label it held");
    assert!(tended.status.success(), "`zirbana tend` ended with {}: {}", tended.status, String::from_utf8_lossy(&tended.stderr));
    assert_eq!(after, [false; 3], "decision 252: `tend` removed the container, network, and volume whose engine's socket refused a connect");
    Ok(())
}
