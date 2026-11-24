//! Trial [03] of `docs/ARCHITECTURE.md` section 09, its first half: `zirbana session attach` in a process group of its own holds its runner's
//! label, the case labels a container, a network, and a volume with it, the group is killed by `SIGKILL`, and the session process, outside that
//! group, removes all three 10 seconds after the connection closed and within 15 (decisions 244 to 248), then exits 60 seconds after that
//! removal ended (decision 247).
//!
//! Owed by the `tend` slice, the second half: `serve` killed too, and `zirbana tend` seen removing what it left.
//!
//! The engine runs under a home of its own in the system's temporary folder, whose `.zirbana` holds the session's lock, socket, and log, and
//! whose engine endpoint is a link to the socket of the `docker` program's current context, Colima's on a Mac. The case builds the engine
//! through Cargo and reads the executable from Cargo's messages, since `CARGO_BIN_EXE_zirbana`, which `assert_cmd`'s `cargo_bin_cmd!` reads,
//! is set only for the tests of the package that holds the binary. Every Docker object is named `zirbana-trial-session` and removed by that
//! name on every path out, and the case waits for the session process to exit before its home is removed.

use core::time::Duration;
use std::collections::HashMap;
use std::fs::TryLockError;
use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::path::PathBuf;
use std::process::Stdio;

use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, NetworkCreateRequest, VolumeCreateRequest};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, RemoveContainerOptions, RemoveVolumeOptions};
use cargo_metadata::Message;
use futures::TryStreamExt as _;
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Deserialize;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_drivers::docker::reached;
use zirbana_planner::access::endpoint;
use zirbana_resolver::Os;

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
}

#[tokio::test]
async fn session_removes_a_killed_callers_objects_and_then_exits() -> Result<(), Untried> {
    /// The name of every object the case makes.
    const NAME: &str = "zirbana-trial-session";
    /// An image pinned by digest, which runs `sleep`.
    const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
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
    let failed = |what: &str, output: &std::process::Output| io::Error::other(format!("{what} ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr)));
    // The socket of the daemon the `docker` program reaches.
    let context = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?;
    context.status.success().ok_or_else(|| failed("docker context inspect", &context))?;
    let host = str::from_utf8(&context.stdout).map_err(io::Error::other)?.trim_end();
    let socket = PathBuf::from(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?);
    // The engine as Cargo builds it for this workspace's tests.
    let cargo =
        Command::new(env!("CARGO")).args(["build", "--package", "zirbana", "--message-format", "json-render-diagnostics"]).current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/..")).output().await?;
    cargo.status.success().ok_or_else(|| failed("cargo build of the engine", &cargo))?;
    let built = Message::parse_stream(cargo.stdout.as_slice()).map(|message| {
        message.map(|message| match message {
            Message::CompilerArtifact(artifact) if artifact.target.name == "zirbana" => artifact.executable,
            _ => None,
        })
    });
    let engine = built.collect::<io::Result<Vec<_>>>()?.into_iter().flatten().next_back().ok_or_else(|| io::Error::other("cargo named no engine it built"))?;
    let home = TempDir::new()?;
    let folder = home.path().join(".zirbana");
    let system = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let endpoint = endpoint(system, &folder);
    if let Some(parent) = endpoint.parent().filter(|_| endpoint.starts_with(&folder)) {
        fs_err::tokio::create_dir_all(parent).await?;
        fs_err::tokio::symlink(&socket, &endpoint).await?;
    }
    let docker = reached(&socket)?;
    let missing = |removal: Result<(), Error>| match removal {
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        removal => removal,
    };
    let cleared = async || {
        missing(docker.remove_container(NAME, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await)?;
        missing(docker.remove_network(NAME).await)?;
        missing(docker.remove_volume(NAME, None::<RemoveVolumeOptions>).await)
    };
    // Whether Docker holds an object of the case under each kind: container, network, volume.
    let held = async || {
        let found = |found: Result<(), Error>| match found {
            Ok(()) => Ok(true),
            Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(false),
            Err(error) => Err(error),
        };
        Ok::<_, Error>([found(docker.inspect_container(NAME, None).await.map(drop))?, found(docker.inspect_network(NAME, None).await.map(drop))?, found(docker.inspect_volume(NAME).await.map(drop))?])
    };
    cleared().await?;
    let mut attach = Command::new(engine.as_std_path())
        .args(["session", "attach"])
        .env("HOME", home.path())
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let run = async {
        let mut line = String::new();
        BufReader::new(attach.stdout.take().ok_or_else(|| io::Error::other("attach has no stdout"))?).read_line(&mut line).await?;
        let Answer { result: label } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&line))?;
        // The container, network, and volume of the case, each holding the session label (decision 248).
        let labels = HashMap::from([("zirbana.session".to_owned(), label)]);
        docker.create_image(Some(CreateImageOptions { from_image: Some(BASE.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
        docker.create_network(NetworkCreateRequest { name: NAME.to_owned(), labels: Some(labels.clone()), ..NetworkCreateRequest::default() }).await?;
        docker.create_volume(VolumeCreateRequest { name: Some(NAME.to_owned()), labels: Some(labels.clone()), ..VolumeCreateRequest::default() }).await?;
        let body = ContainerCreateBody { image: Some(BASE.to_owned()), cmd: Some(vec!["sleep".to_owned(), "600".to_owned()]), labels: Some(labels), ..ContainerCreateBody::default() };
        docker.create_container(Some(CreateContainerOptions { name: Some(NAME.to_owned()), ..CreateContainerOptions::default() }), body).await?;
        docker.start_container(NAME, None).await?;
        let before = held().await?;
        let group = attach.id().ok_or_else(|| io::Error::other("attach ended before its kill")).and_then(|id| i32::try_from(id).map_err(io::Error::other))?;
        kill_process_group(Pid::from_raw(group).ok_or_else(|| io::Error::other("attach has no process id"))?, Signal::KILL).map_err(io::Error::from)?;
        let killed = Instant::now();
        let status = attach.wait().await?;
        let gone = first(killed, Duration::from_millis(250), Duration::from_secs(20), async || Ok(held().await? == [false; 3])).await?;
        let lock = folder.join(format!("session/{}.lock", env!("CARGO_PKG_VERSION")));
        // The lock can be taken once the session process that held it exited.
        let free = async || match fs_err::tokio::File::open(&lock).await?.into_std().await.try_lock() {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(error)) => Err(Untried::Io(error)),
        };
        let exited = first(killed, Duration::from_secs(1), Duration::from_secs(100), free).await?;
        Ok::<_, Untried>((before, status, gone, exited))
    }
    .await;
    let (removed, log) = (cleared().await, fs_err::tokio::read_to_string(folder.join("logs/session.log")).await);
    let (before, status, gone, exited) = run?;
    removed?;
    let log = log?;
    let shown = |at: Option<Duration>| at.map_or_else(|| "never within its limit".to_owned(), |at| format!("{:.2} s", at.as_secs_f64()));
    let measured = format!("objects gone {} after the kill, the session process exited {} after it, its log: ", shown(gone), shown(exited));
    assert_eq!(before, [true; 3], "the container, network, and volume held the label before the kill");
    assert_eq!(status.signal(), Some(9), "`attach` ended by the group's SIGKILL");
    assert!(gone.is_some_and(|gone| (Duration::from_secs(10)..=Duration::from_secs(15)).contains(&gone)), "decisions 247 and 248: {measured}{log}");
    assert!(exited.is_some_and(|exited| (Duration::from_secs(70)..=Duration::from_secs(90)).contains(&exited)), "decision 247: {measured}{log}");
    Ok(())
}
