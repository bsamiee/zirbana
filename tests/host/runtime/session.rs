use core::assert_matches;
use core::time::Duration;
use std::collections::HashMap;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;

use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, NetworkCreateRequest, VolumeCreateRequest};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions};
use futures::TryStreamExt;
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{self, Instant};
use zirbana_deployment::session::VERSION;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::project::{Label, session_labels};
use zirbana_document::session;
use zirbana_plan::folder::{EngineHome, Own, kept};
use zirbana_session::client::Lease;

use crate::support::cleanup::Cleanup;
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::{home, removed, unique};

const IMAGE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
const WAIT: Duration = Duration::from_secs(30);
const GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Deserialize)]
struct Acknowledgement {
    jsonrpc: String,
    id: u64,
    result: session::Label,
}

async fn attach(engine: &Path, home: &Path) -> Result<(Child, session::Label), Box<dyn core::error::Error>> {
    let mut child = Command::new(engine)
        .args(["session", "attach"])
        .env("HOME", home)
        .env("DOCKER_HOST", docker_host()?)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.take().ok_or_else(|| io::Error::other("attach opened no acknowledgement stream"))?;
    let line = time::timeout(WAIT, BufReader::new(stdout).lines().next_line()).await??.ok_or_else(|| io::Error::other("attach exited before returning a lease"))?;
    let Acknowledgement { jsonrpc, id, result } = zirbana_document::wire::read(line.as_bytes())?;
    assert_eq!((jsonrpc.as_str(), id), ("2.0", 0), "session attach forwards the JSON-RPC hold acknowledgement");
    Ok((child, result))
}

async fn allocate(docker: &Docker, name: &str, labels: HashMap<String, String>) -> Result<String, Box<dyn core::error::Error>> {
    let (network, volume) = tokio::join!(
        docker.create_network(NetworkCreateRequest { name: name.to_owned(), labels: Some(labels.clone()), ..NetworkCreateRequest::default() }),
        docker.create_volume(VolumeCreateRequest { name: Some(name.to_owned()), labels: Some(labels.clone()), ..VolumeCreateRequest::default() })
    );
    network?;
    volume?;
    let body = ContainerCreateBody {
        image: Some(IMAGE.to_owned()),
        cmd: Some(["sleep", "600"].map(str::to_owned).into()),
        labels: Some(labels),
        volumes: Some(vec!["/anonymous".to_owned()]),
        ..ContainerCreateBody::default()
    };
    let container = docker.create_container(Some(CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() }), body).await?;
    docker.start_container(&container.id, None).await?;
    Ok(docker
        .inspect_container(&container.id, None)
        .await?
        .mounts
        .into_iter()
        .flatten()
        .find_map(|mount| match mount.destination.as_deref() {
            Some("/anonymous") => mount.name,
            _ => None,
        })
        .ok_or_else(|| io::Error::other(format!("{name} has no anonymous volume")))?)
}

async fn present(docker: &Docker, name: &str, anonymous: &str) -> Result<[bool; 4], Error> {
    let found = |answer: Result<(), Error>| match answer {
        Ok(()) => Ok(true),
        Err(Error::DockerResponseServerError { status_code: 404, .. }) => Ok(false),
        Err(error) => Err(error),
    };
    let (container, network, volume, anonymous) = tokio::join!(docker.inspect_container(name, None), docker.inspect_network(name, None), docker.inspect_volume(name), docker.inspect_volume(anonymous));
    Ok([found(container.map(drop))?, found(network.map(drop))?, found(volume.map(drop))?, found(anonymous.map(drop))?])
}

async fn release(docker: &Docker, name: &str, anonymous: &str) -> Result<(), Box<dyn core::error::Error>> {
    removed(docker, vec![name.to_owned()]).await?;
    let mut interval = time::interval(Duration::from_millis(50));
    time::timeout(WAIT, async {
        loop {
            interval.tick().await;
            match present(docker, name, anonymous).await? {
                [false, false, false, false] => break Ok::<_, Error>(()),
                _ => (),
            }
        }
    })
    .await
    .map_err(|error| io::Error::other(format!("container, network and volumes of {name} still exist: {error}")))??;
    Ok(())
}

#[tokio::test]
async fn a_killed_attacher_releases_only_its_lease_and_last_disconnect_reaps_its_resources() -> Result<(), Box<dyn core::error::Error>> {
    let (docker, home, other_home) = (local_docker().await?, home()?, tempfile::tempdir()?);
    let engine = Path::new(env!("CARGO_BIN_EXE_zirbana"));
    let base = unique("host-session");
    let [owned, peer, version, foreign] = ["owned", "peer", "version", "foreign"].map(|kind| format!("{base}-{kind}"));
    let names = [&owned, &peer, &version, &foreign].map(String::clone).to_vec();
    let cleanup = Cleanup::named(&docker, names.clone(), names.clone(), names, Vec::new());
    docker.create_image(Some(CreateImageOptions { from_image: Some(IMAGE.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
    let mut server = crate::support::session(home.path()).await?;
    let result = async {
        let session_home = EngineHome::User(home.path());
        let socket = kept(session_home, Own::Socket { version: VERSION });
        let hold = async |label: &session::Label| {
            let connection = tokio::net::UnixStream::connect(&socket).await?;
            Lease::hold(connection, label).await.map_err(io::Error::other)
        };
        let (mut attach, label) = attach(engine, home.path()).await?;
        let same = time::timeout(WAIT, hold(&label)).await??;
        let peer_label = session::Label::try_new(format!("{label}-other")).map_err(io::Error::other)?;
        let other = time::timeout(WAIT, hold(&peer_label)).await??;
        let marks = session_labels(session_home, label.as_ref())?;
        let versioned = marks.clone().into_iter().chain([(Label::Engine.to_string(), "0.0.1-trial".to_owned())]).collect();
        let peer_marks = session_labels(session_home, peer_label.as_ref())?;
        let foreign_marks = session_labels(EngineHome::User(other_home.path()), label.as_ref())?;
        let (first, second, third, fourth) =
            tokio::join!(allocate(&docker, &owned, marks), allocate(&docker, &peer, peer_marks), allocate(&docker, &version, versioned), allocate(&docker, &foreign, foreign_marks));
        let (first, second, third, fourth) = (first?, second?, third?, fourth?);
        assert_eq!(present(&docker, &owned, &first).await?, [true; 4]);
        assert_eq!(present(&docker, &peer, &second).await?, [true; 4]);
        let pid = attach.id().and_then(|id| i32::try_from(id).ok()).and_then(Pid::from_raw).ok_or_else(|| io::Error::other("attach exited before its process group could be killed"))?;
        kill_process_group(pid, Signal::KILL).map_err(io::Error::from)?;
        assert_eq!(time::timeout(WAIT, attach.wait()).await??.signal(), Some(Signal::KILL.as_raw()));
        drop(other);
        release(&docker, &peer, &second).await?;
        assert_eq!(present(&docker, &owned, &first).await?, [true; 4], "the second lease for the killed attacher's label survives another label's cleanup");
        let disconnected = Instant::now();
        drop(same);
        release(&docker, &owned, &first).await?;
        assert!(disconnected.elapsed() >= GRACE, "last-holder cleanup observed before the declared grace expired");
        assert!(time::timeout(WAIT, server.wait()).await??.success(), "the idle session server exits after its final cleanup");
        assert_matches!(tokio::net::UnixStream::connect(&socket).await, Err(error) if error.kind() == io::ErrorKind::NotFound);
        assert_eq!(present(&docker, &version, &third).await?, [true; 4], "cleanup preserves objects of a different engine version");
        assert_eq!(present(&docker, &foreign, &fourth).await?, [true; 4], "cleanup preserves the same label in a different home");
        Ok::<_, Box<dyn core::error::Error>>(())
    }
    .await;
    let status = match server.try_wait() {
        Ok(Some(_)) => Ok(()),
        Ok(None) => server.kill().await,
        Err(error) => Err(error),
    };
    let cleaned = cleanup.closed().await;
    result?;
    status?;
    cleaned?;
    Ok(())
}
