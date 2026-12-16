use core::time::Duration;
use std::collections::HashMap;
use std::fs::TryLockError;
use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::{Output, Stdio};

use bollard::Docker;
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, NetworkCreateRequest, VolumeCreateRequest};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions, RemoveVolumeOptions};
use cargo_metadata::camino::Utf8PathBuf;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use rustix::process::{Pid, Signal, kill_process, kill_process_group};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{self, Instant};
use zirbana_docker::{DockerError, Label, endpoint, expiring_labels, reached};
use zirbana_document::SYSTEM;
use zirbana_plan::{EngineHome, Own, kept};

use crate::support::{built, home};

#[derive(Debug, Deserialize)]
struct Answer {
    result: String,
}

#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error(transparent)]
    Api(#[from] Error),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Answer(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("Docker holds objects a sweep reads that are not this case's, which `tend` would judge: {0:?}")]
    Foreign(Vec<String>),
}

fn failed(what: &str, output: &Output) -> io::Error { io::Error::other(format!("{what} ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))) }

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
    let Answer { result: label } = zirbana_document::read(line.as_bytes())?;
    Ok((attach, label))
}

async fn made(docker: &Docker, name: &str, labels: &HashMap<String, String>) -> Result<Option<String>, Error> {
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

async fn cleared(docker: &Docker, name: &str) -> Result<(), Error> {
    let missing = |removal: Result<(), Error>| match removal {
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        removal => removal,
    };
    missing(docker.remove_container(name, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await)?;
    missing(docker.remove_network(name).await)?;
    missing(docker.remove_volume(name, None::<RemoveVolumeOptions>).await)
}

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
    const OTHERS: [&str; 2] = ["zirbana-trial-session-other-label", "zirbana-trial-session-other-engine"];
    async fn first(from: Instant, step: Duration, limit: Duration, holds: impl AsyncFn() -> Result<bool, Untried>) -> Result<Option<Duration>, Untried> {
        let tries = stream::repeat(()).filter_map(async |()| match (holds().await, from.elapsed()) {
            (Ok(true), at) => Some(Ok(Some(at))),
            (Ok(false), at) if at > limit => Some(Ok(None)),
            (Ok(false), _) => {
                time::sleep(step).await;
                None
            }
            (Err(error), _) => Some(Err(error)),
        });
        core::pin::pin!(tries).select_next_some().await
    }
    let (engine, (home, folder)) = (built("zirbana", &["--package", "zirbana-cli"], []).await?, home().await?);
    let docker = reached(&endpoint(SYSTEM, EngineHome::User(home.path())))?;
    cleared(&docker, NAME).await?;
    stream::iter(OTHERS).then(|other| cleared(&docker, other)).try_collect::<()>().await?;
    let run = async {
        let (mut attach, label) = attached(&engine, home.path()).await?;
        let anonymous = made(&docker, NAME, &HashMap::from([(Label::Session.to_string(), label.clone()), (Label::Engine.to_string(), env!("CARGO_PKG_VERSION").to_owned())])).await?;
        made(&docker, OTHERS[0], &HashMap::from([(Label::Session.to_string(), format!("{label}-other")), (Label::Engine.to_string(), env!("CARGO_PKG_VERSION").to_owned())])).await?;
        made(&docker, OTHERS[1], &HashMap::from([(Label::Session.to_string(), label), (Label::Engine.to_string(), "0.0.1-trial".to_owned())])).await?;
        let before = held(&docker, NAME).await?;
        let group = attach.id().ok_or_else(|| io::Error::other("attach ended before its kill")).and_then(|id| i32::try_from(id).map_err(io::Error::other))?;
        kill_process_group(Pid::from_raw(group).ok_or_else(|| io::Error::other("attach has no process id"))?, Signal::KILL).map_err(io::Error::from)?;
        let killed = Instant::now();
        let status = attach.wait().await?;
        let gone = first(killed, Duration::from_millis(250), Duration::from_secs(20), async || Ok(held(&docker, NAME).await? == [false; 3])).await?;
        let (version, owner) = (env!("CARGO_PKG_VERSION"), EngineHome::User(home.path()));
        let [starting, serving] = [Own::SocketLock { version }, Own::SessionLock { version }].map(|own| kept(owner, own));
        let shared = async |lock: &Path| match fs_err::tokio::File::open(lock).await?.into_std().await.try_lock_shared() {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(error)) => Err(Untried::Io(error)),
        };
        let free = async || Ok::<_, Untried>(shared(&starting).await? && shared(&serving).await?);
        let exited = first(killed, Duration::from_secs(1), Duration::from_secs(100), free).await?;
        let listening = fs_err::tokio::try_exists(kept(owner, Own::Socket { version })).await?;
        let unmounted = match futures::future::OptionFuture::from(anonymous.as_ref().map(|volume| docker.inspect_volume(volume))).await {
            Some(Err(Error::DockerResponseServerError { status_code: 404, message: _ })) => Ok(true),
            Some(Err(error)) => Err(error),
            Some(Ok(_)) | None => Ok(false),
        }?;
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
    assert!(gone.is_some_and(|gone| (Duration::from_secs(10)..=Duration::from_secs(15)).contains(&gone)), "{measured}{log}");
    assert!(exited.is_some_and(|exited| (Duration::from_secs(70)..=Duration::from_secs(90)).contains(&exited)), "{measured}{log}");
    assert_eq!(kept, [[true; 3]; 2], "the objects of another label and of another engine's version stay");
    assert!(unmounted, "the container went with its anonymous volume");
    assert!(!listening, "the idle session process removed its socket file before it exited, so a later `attach` starts its own");
    Ok(())
}

#[tokio::test]
async fn tend_removes_what_a_killed_session_process_left() -> Result<(), Untried> {
    const NAME: &str = "zirbana-trial-session-tend";
    let (engine, (home, folder)) = (built("zirbana", &["--package", "zirbana-cli"], []).await?, home().await?);
    let docker = reached(&endpoint(SYSTEM, EngineHome::User(home.path())))?;
    cleared(&docker, NAME).await?;
    let mut foreign = stream::iter(expiring_labels())
        .then(async |filter| {
            let containers =
                docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(HashMap::from([("label".to_owned(), vec![filter])])), ..ListContainersOptions::default() })).await?;
            Ok::<_, Error>(containers.into_iter().flat_map(|container| container.names.unwrap_or_default()).collect::<Vec<_>>())
        })
        .try_concat()
        .await?;
    let session = Some(HashMap::from([("label".to_owned(), vec![Label::Session.to_string()])]));
    foreign.extend(docker.list_networks(Some(ListNetworksOptions { filters: session.clone() })).await?.into_iter().filter_map(|network| network.name));
    foreign.extend(docker.list_volumes(Some(ListVolumesOptions { filters: session })).await?.volumes.into_iter().flatten().map(|volume| volume.name));
    foreign.retain(|name| name.trim_start_matches('/') != NAME);
    foreign.is_empty().then_some(()).ok_or(Untried::Foreign(foreign))?;
    let run = async {
        let (mut attach, label) = attached(&engine, home.path()).await?;
        let anonymous = made(&docker, NAME, &HashMap::from([(Label::Session.to_string(), label), (Label::Engine.to_string(), env!("CARGO_PKG_VERSION").to_owned())])).await?;
        let lock = folder.join(format!("session/{}.lock", env!("CARGO_PKG_VERSION")));
        let holder = Command::new("lsof").arg("-t").arg(&lock).output().await?;
        holder.status.success().ok_or_else(|| failed("lsof of the session's lock", &holder))?;
        let serve = str::from_utf8(&holder.stdout).map_err(io::Error::other)?.trim().parse::<i32>().map_err(io::Error::other)?;
        kill_process(Pid::from_raw(serve).ok_or_else(|| io::Error::other("the session process has no id"))?, Signal::KILL).map_err(io::Error::from)?;
        let group = attach.id().ok_or_else(|| io::Error::other("attach ended before its kill")).and_then(|id| i32::try_from(id).map_err(io::Error::other))?;
        kill_process_group(Pid::from_raw(group).ok_or_else(|| io::Error::other("attach has no process id"))?, Signal::KILL).map_err(io::Error::from)?;
        attach.wait().await?;
        time::sleep(Duration::from_secs(12)).await;
        let left = held(&docker, NAME).await?;
        let tended = Command::new(engine.as_std_path()).arg("tend").env("HOME", home.path()).output().await?;
        let unmounted = match futures::future::OptionFuture::from(anonymous.as_ref().map(|volume| docker.inspect_volume(volume))).await {
            Some(Err(Error::DockerResponseServerError { status_code: 404, message: _ })) => Ok(true),
            Some(Err(error)) => Err(error),
            Some(Ok(_)) | None => Ok(false),
        }?;
        Ok::<_, Untried>((left, tended, held(&docker, NAME).await?, unmounted))
    }
    .await;
    let removed = cleared(&docker, NAME).await;
    let (left, tended, after, unmounted) = run?;
    removed?;
    assert!(unmounted, "`tend` removed the container with its anonymous volume");
    assert_eq!(left, [true; 3], "the killed session process removed nothing of the label it held");
    assert!(tended.status.success(), "`zirbana tend` ended with {}: {}", tended.status, String::from_utf8_lossy(&tended.stderr));
    assert_eq!(after, [false; 3], "`tend` removed the container, network, and volume whose engine's socket refused a connect");
    Ok(())
}
