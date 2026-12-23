use core::assert_matches;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;

use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, NetworkCreateRequest, VolumeCreateRequest};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions};
use futures::TryStreamExt;
use jsonrpsee_types::{Id, Response, ResponsePayload, TwoPointZero};
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::time::{self, Instant};
use zirbana_deployment::host::Engine;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::ownership::{self, NAMESPACE};
use zirbana_docker::{Docker, Label};
use zirbana_leases::{Client, LeaseKey, LeaseState};

use crate::support::cleanup::Cleanup;
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::{home, removed, unique};

const IMAGE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
const WAIT: Duration = Duration::from_secs(30);
const GRACE: Duration = Duration::from_secs(2);

async fn attach(engine: &Path, home: &Path) -> Result<(Child, LeaseKey), Box<dyn core::error::Error>> {
    let mut child = Command::new(engine)
        .args(["internal", "hold"])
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
    match serde_json::from_str::<Response<'_, LeaseKey>>(&line)? {
        Response { jsonrpc: Some(TwoPointZero), id: Id::Number(0), payload: ResponsePayload::Success(label), .. } => Ok((child, label.into_owned())),
        response => Err(io::Error::other(format!("session attach returned an invalid hold acknowledgement: {response:?}")).into()),
    }
}

async fn allocate(docker: &Docker, name: &str, labels: HashMap<String, String>) -> Result<String, Box<dyn core::error::Error>> {
    let (network, volume) = tokio::join!(
        docker.api().create_network(NetworkCreateRequest { name: name.to_owned(), labels: Some(labels.clone()), ..NetworkCreateRequest::default() }),
        docker.api().create_volume(VolumeCreateRequest { name: Some(name.to_owned()), labels: Some(labels.clone()), ..VolumeCreateRequest::default() })
    );
    network?;
    volume?;
    let body = ContainerCreateBody {
        image: Some(IMAGE.to_owned()),
        cmd: Some(["sleep", "600"].map(str::to_owned).into()),
        labels: Some(labels),
        volumes: Some(vec!["/anonymous".to_owned()]),
        host_config: Some(HostConfig {
            network_mode: Some(name.to_owned()),
            mounts: Some(vec![Mount { target: Some("/named".to_owned()), source: Some(name.to_owned()), typ: Some(MountType::VOLUME), ..Mount::default() }]),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    let container = docker.api().create_container(Some(CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() }), body).await?;
    docker.api().start_container(&container.id, None).await?;
    Ok(docker
        .api()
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
    let (container, network, volume, anonymous) =
        tokio::join!(docker.api().inspect_container(name, None), docker.api().inspect_network(name, None), docker.api().inspect_volume(name), docker.api().inspect_volume(anonymous));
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

async fn lease_state(observer: &mut Client<UnixStream>, label: &LeaseKey, expected: impl Fn(Option<&LeaseState>) -> bool) -> Result<(), Box<dyn core::error::Error>> {
    let mut interval = time::interval(Duration::from_millis(20));
    let mut last = None;
    time::timeout(WAIT, async {
        loop {
            interval.tick().await;
            last = observer.status().await?.leases.remove(label);
            match expected(last.as_ref()) {
                true => break Ok::<_, zirbana_leases::LeaseError>(()),
                false => (),
            }
        }
    })
    .await
    .map_err(|error| io::Error::other(format!("lease {label} did not reach the expected state, last state {last:?}: {error}")))??;
    Ok(())
}

#[tokio::test]
async fn a_killed_attacher_releases_only_its_lease_and_last_disconnect_reaps_its_resources() -> Result<(), Box<dyn core::error::Error>> {
    let (docker, home, other_home) = (local_docker().await?, home()?, tempfile::tempdir()?);
    let engine = Path::new(env!("CARGO_BIN_EXE_zirbana"));
    let base = unique("host-session");
    let [owned, peer, older, foreign] = ["owned", "peer", "version", "foreign"].map(|kind| format!("{base}-{kind}"));
    let names = [&owned, &peer, &older, &foreign].map(String::clone).to_vec();
    let cleanup = Cleanup::named(&docker, names.clone(), names.clone(), names, Vec::new());
    docker.api().create_image(Some(CreateImageOptions { from_image: Some(IMAGE.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
    let mut server = crate::support::session(home.path()).await?;
    let result = async {
        let session_home = EngineHome::User(home.path());
        let version = Engine::read(engine.to_owned())?.version;
        let socket = session_home.path(Location::Socket { version: &version });
        let hold = async |label: &LeaseKey| {
            let mut session = Client::new(UnixStream::connect(&socket).await?);
            session.hold(label).await.map_err(io::Error::other)?;
            Ok::<_, io::Error>(session)
        };
        let (mut attach, label) = attach(engine, home.path()).await?;
        let mut observer = Client::new(UnixStream::connect(&socket).await?);
        let same = time::timeout(WAIT, hold(&label)).await??;
        let peer_label = LeaseKey::try_new(format!("{label}-other"))?;
        let other = time::timeout(WAIT, hold(&peer_label)).await??;
        let holders = |holders| LeaseState::Held { holders, expires_in_ms: None };
        let status = time::timeout(WAIT, observer.status()).await??;
        assert_eq!(status.leases, BTreeMap::from([(label.clone(), holders(2)), (peer_label.clone(), holders(1))]));
        let labels = |home, label: &LeaseKey| ownership::session(home, &version, label.as_ref()).map(|owner| owner.labels(&NAMESPACE));
        let marks = labels(session_home, &label)?;
        let versioned = marks.clone().into_iter().chain([(NAMESPACE.key(Label::Engine), "0.0.1-trial".to_owned())]).collect();
        let peer_marks = labels(session_home, &peer_label)?;
        let foreign_marks = labels(EngineHome::User(other_home.path()), &label)?;
        let (first, second, third, fourth) =
            tokio::join!(allocate(&docker, &owned, marks), allocate(&docker, &peer, peer_marks), allocate(&docker, &older, versioned), allocate(&docker, &foreign, foreign_marks));
        let (first, second, third, fourth) = (first?, second?, third?, fourth?);
        assert_eq!(present(&docker, &owned, &first).await?, [true; 4]);
        assert_eq!(present(&docker, &peer, &second).await?, [true; 4]);
        assert_eq!(present(&docker, &older, &third).await?, [true; 4]);
        assert_eq!(present(&docker, &foreign, &fourth).await?, [true; 4]);
        let pid = attach.id().and_then(|id| i32::try_from(id).ok()).and_then(Pid::from_raw).ok_or_else(|| io::Error::other("attach exited before its process group could be killed"))?;
        kill_process_group(pid, Signal::KILL).map_err(io::Error::from)?;
        assert_eq!(time::timeout(WAIT, attach.wait()).await??.signal(), Some(Signal::KILL.as_raw()));
        lease_state(&mut observer, &label, |state| state == Some(&holders(1))).await?;
        assert_eq!(present(&docker, &owned, &first).await?, [true; 4], "the direct hold survives the loss of the CLI attacher");
        drop(same);
        lease_state(&mut observer, &label, |state| matches!(state, Some(LeaseState::Grace { expires_in_ms: Some(_) }))).await?;
        let renewed = time::timeout(WAIT, hold(&label)).await??;
        lease_state(&mut observer, &label, |state| state == Some(&holders(1))).await?;
        drop(other);
        release(&docker, &peer, &second).await?;
        lease_state(&mut observer, &peer_label, |state| state.is_none()).await?;
        assert_eq!(present(&docker, &owned, &first).await?, [true; 4], "reacquiring the label during grace preserves its attached resources through the peer's cleanup");
        let disconnected = Instant::now();
        drop(renewed);
        release(&docker, &owned, &first).await?;
        assert!(disconnected.elapsed() >= GRACE, "last-holder cleanup observed before the declared grace expired");
        lease_state(&mut observer, &label, |state| state.is_none()).await?;
        drop(observer);
        assert!(time::timeout(WAIT, server.wait()).await??.success(), "the idle session server exits after its final cleanup");
        assert_matches!(UnixStream::connect(&socket).await, Err(error) if error.kind() == io::ErrorKind::NotFound);
        assert_eq!(present(&docker, &older, &third).await?, [true; 4], "cleanup preserves objects of a different engine version");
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
