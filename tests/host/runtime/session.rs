use core::time::Duration;
use std::collections::HashMap;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;

use bollard::Docker;
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, NetworkCreateRequest, VolumeCreateRequest};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions};
use futures::TryStreamExt;
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{self, Instant};
use zirbana_deployment::DeploymentError;
use zirbana_docker::{DockerError, Label, session_labels};
use zirbana_plan::EngineHome;

use crate::support::endpoint::docker_host;
use crate::support::{Cleanup, home, local_docker, removed, session, unique};

#[derive(Debug, Deserialize)]
struct Answer {
    result: zirbana_document::Label,
}

#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error(transparent)]
    Api(#[from] Error),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Answer(#[from] serde_path_to_error::Error<serde_json::Error>),
}

async fn attached(engine: &Path, home: &Path) -> Result<(Child, zirbana_document::Label), Untried> {
    let mut attach = Command::new(engine)
        .args(["session", "attach"])
        .env("HOME", home)
        .env("DOCKER_HOST", docker_host()?)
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
    let name = unique("host-session");
    let others = [format!("{name}-other-label"), format!("{name}-other-engine"), format!("{name}-other-home")];
    let (engine, (home, _folder)) = (Path::new(env!("CARGO_BIN_EXE_zirbana")), home().await?);
    let docker = local_docker().await?;
    let names = core::iter::once(name.clone()).chain(others.iter().cloned()).collect::<Vec<_>>();
    let cleanup = Cleanup::named(&docker, names.clone(), names.clone(), names, Vec::new());
    let mut session = session(home.path()).await?;
    let run = async {
        let hold = async |label: &zirbana_document::Label| {
            let (connection, _) = time::timeout(Duration::from_secs(20), zirbana_deployment::held(home.path(), label)).await.map_err(io::Error::from)??;
            Ok::<_, Untried>(connection)
        };
        let (mut attach, label) = attached(engine, home.path()).await?;
        let session_home = EngineHome::User(home.path());
        let marks = session_labels(session_home, label.as_ref())?;
        let anonymous = made(&docker, &name, &marks).await?;
        let peer_label = zirbana_document::Label::try_new(format!("{label}-other")).map_err(io::Error::other)?;
        let peer = hold(&peer_label).await?;
        made(&docker, &others[0], &session_labels(session_home, peer_label.as_ref())?).await?;
        let different = marks.into_iter().chain([(Label::Engine.to_string(), "0.0.1-trial".to_owned())]).collect();
        made(&docker, &others[1], &different).await?;
        let other_home = tempfile::tempdir()?;
        made(&docker, &others[2], &session_labels(EngineHome::User(other_home.path()), label.as_ref())?).await?;
        let before = held(&docker, &name).await?;
        let group = attach.id().ok_or_else(|| io::Error::other("attach ended before its kill")).and_then(|id| i32::try_from(id).map_err(io::Error::other))?;
        kill_process_group(Pid::from_raw(group).ok_or_else(|| io::Error::other("attach has no process id"))?, Signal::KILL).map_err(io::Error::from)?;
        let killed = Instant::now();
        let status = attach.wait().await?;
        removed(&docker, vec![name.clone()]).await?;
        let gone = killed.elapsed();
        let settled = hold(&label).await?;
        let active = held(&docker, &others[0]).await?;
        let left = held(&docker, &name).await?;
        let unmounted = match futures::future::OptionFuture::from(anonymous.as_ref().map(|volume| docker.inspect_volume(volume))).await {
            Some(Err(Error::DockerResponseServerError { status_code: 404, message: _ })) => Ok(true),
            Some(Err(error)) => Err(error),
            Some(Ok(_)) | None => Ok(false),
        }?;
        drop(settled);
        drop(peer);
        removed(&docker, vec![others[0].clone()]).await?;
        let exited = time::timeout(Duration::from_secs(20), session.wait()).await.map_err(io::Error::from)??;
        let before_exit = killed.elapsed();
        let released = held(&docker, &others[0]).await?;
        let elsewhere = [held(&docker, &others[1]).await?, held(&docker, &others[2]).await?];
        Ok::<_, Untried>((before, status, gone, exited, before_exit, (active, released, elsewhere), left, unmounted))
    }
    .await;
    let stopped = session.kill().await;
    let cleaned = cleanup.closed().await;
    let (before, status, gone, exited, before_exit, (active, released, elsewhere), left, unmounted) = run?;
    cleaned?;
    stopped?;
    assert_eq!(before, [true; 3], "the container, network and volume hold the label before the kill");
    assert_eq!(status.signal(), Some(9), "attach ended by the caller group's SIGKILL");
    assert!(gone >= Duration::from_secs(2), "the session holds its objects until the lease expires, removing them after {gone:?}");
    assert!(exited.success() && before_exit >= gone, "the idle session exits after cleanup, after {before_exit:?}");
    assert_eq!(active, [true; 3], "resources for another live label survive the killed caller's cleanup");
    assert_eq!(released, [false; 3], "the peer's resources are removed after its hold closes");
    assert_eq!(elsewhere, [[true; 3]; 2], "resources for another engine version or home survive shutdown");
    assert_eq!(left, [false; 3], "the session's container, network and named volume are removed");
    assert!(unmounted, "the container went with its anonymous volume");
    Ok(())
}
