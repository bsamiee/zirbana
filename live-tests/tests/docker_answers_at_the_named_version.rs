//! The Docker transport of phase 05: the engine reaches a daemon over a Unix stream through `bollard`'s custom transport, names API 1.53 and
//! `Host: api.moby.localhost` on every request over a connection of its own, and reports an older daemon's refusal with the command that
//! installs the release it pins (decisions 200, 202, 395, and 396), and waits at most 120 seconds for the head of an answer, so a wait on an
//! exit, whose head Docker sends at once, outlasts that limit (decision 397).
//!
//! Docker of this computer is the daemon of the `docker` program's current context, Colima's on a Mac. The older daemon is
//! `docker:28.0.4-dind`, Docker 28.0.4 at API 1.48, the release GitHub's `ubuntu-24.04` runner holds, run on that daemon as the container
//! `zirbana-trial-outdated` and reached from this computer through a Unix socket of the case's own, relayed to its published port. The case
//! removes that container and its image before it asserts. The wait runs `busybox` for 6 seconds as `zirbana-trial-wait` under a limit of 2,
//! and removes it before it asserts.

use core::assert_matches;
use core::time::Duration;
use std::io;
use std::path::{Path, PathBuf};

use bollard::Docker;
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, HostConfig, PortBinding};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, InspectContainerOptions, LogsOptions, RemoveContainerOptions, RemoveImageOptions, WaitContainerOptions};
use futures::TryStreamExt as _;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_drivers::docker::{DriverError, endpoint, reached};
use zirbana_resolver::Os;

const OUTDATED: &str = "docker:28.0.4-dind";

/// An image pinned by digest, for a container that runs a few seconds.
const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

/// The socket of the daemon the `docker` program reaches.
async fn socket() -> Result<PathBuf, Error> {
    let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("docker context inspect ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    let host = str::from_utf8(&output.stdout)?.trim_end();
    Ok(PathBuf::from(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?))
}

#[rstest]
#[case::macos(Os::Macos, "/Users/zirbana-trial/.zirbana/colima/zirbana/docker.sock")]
#[case::linux(Os::Linux, "/var/run/docker.sock")]
fn the_endpoint_is_the_engine_s_colima_guest_on_a_mac_and_the_system_daemon_on_linux(#[case] os: Os, #[case] socket: &str) {
    assert_eq!(endpoint(os, Path::new("/Users/zirbana-trial/.zirbana")), Path::new(socket), "the socket of {os:?} for the engine's folder /Users/zirbana-trial/.zirbana");
}

/// Accepts one connection, reads the head of its request, answers `{}`, and returns that head with the connection, still open.
async fn answered(listener: &UnixListener) -> io::Result<(Vec<String>, UnixStream)> {
    let mut lines = BufReader::new(listener.accept().await?.0).lines();
    let mut head = Vec::new();
    while let Some(line) = lines.next_line().await?.filter(|line| !line.is_empty()) {
        head.push(line);
    }
    let mut stream = lines.into_inner().into_inner();
    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}").await?;
    Ok((head, stream))
}

#[tokio::test]
async fn every_request_names_the_version_and_the_host_over_a_connection_of_its_own() -> Result<(), Error> {
    let folder = TempDir::new()?;
    let listener = UnixListener::bind(folder.path().join("docker.sock"))?;
    let docker = reached(&folder.path().join("docker.sock"))?;
    let answering = async {
        let (first, _open) = answered(&listener).await?;
        let (second, _) = answered(&listener).await?;
        io::Result::Ok([first, second])
    };
    let asking = async {
        docker.ping().await?;
        docker.inspect_container("zirbana-trial-transport", Some(InspectContainerOptions { size: true })).await.map(drop)
    };
    let (heads, asked) = time::timeout(Duration::from_secs(10), async { tokio::join!(answering, asking) }).await.map_err(io::Error::from)?;
    asked?;
    let heads = heads?;
    let lines = heads.iter().map(|head| head.first().map(String::as_str)).collect::<Vec<_>>();
    assert_eq!(
        lines,
        [Some("GET /v1.53/_ping HTTP/1.1"), Some("GET /v1.53/containers/zirbana-trial-transport/json?size=true HTTP/1.1")],
        "each request names API 1.53 in its path, on a second connection while the first stays open"
    );
    for head in &heads {
        let hosts = head.iter().filter_map(|line| line.split_once(':')).filter(|(name, _)| name.eq_ignore_ascii_case("host")).map(|(_, value)| value.trim()).collect::<Vec<_>>();
        assert_eq!(hosts, ["api.moby.localhost"], "one Host header, Moby's own for a local socket, in {head:?}");
    }
    Ok(())
}

#[rstest]
#[case::another_refusal(400, "invalid filter 'zirbana-trial'")]
#[case::too_old(400, "client version 1.53 is too old. Minimum supported API version is 1.54")]
#[case::another_status(500, "client version 1.53 is too new. Maximum supported API version is 1.48")]
fn a_refusal_other_than_the_version_s_stays_docker_s_own(#[case] status_code: u16, #[case] message: &str) {
    let refusal = DriverError::from(Error::DockerResponseServerError { status_code, message: message.to_owned() });
    assert_matches!(refusal, DriverError::Docker(Error::DockerResponseServerError { status_code: _, message: _ }), "status {status_code} with {message:?}");
}

#[tokio::test]
async fn docker_of_this_computer_answers_the_engine() -> Result<(), Error> {
    let docker = reached(&socket().await?)?;
    assert_eq!(docker.ping().await?, "OK", "Docker answers its ping to a request that names API 1.53 and a Host");
    Ok(())
}

/// Runs Docker 28.0.4 as a container of the daemon of this computer, and returns what it answers the engine through a socket relayed to its
/// published port.
async fn outdated(docker: &Docker, folder: &Path) -> Result<Result<String, DriverError>, Error> {
    const NAME: &str = "zirbana-trial-outdated";
    let port = "2375/tcp".to_owned();
    let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: None };
    let host_config = HostConfig { privileged: Some(true), port_bindings: Some([(port.clone(), Some(vec![binding]))].into()), ..HostConfig::default() };
    let body = ContainerCreateBody { image: Some(OUTDATED.to_owned()), env: Some(vec!["DOCKER_TLS_CERTDIR=".to_owned()]), host_config: Some(host_config), ..ContainerCreateBody::default() };
    docker.create_container(Some(CreateContainerOptions { name: Some(NAME.to_owned()), ..CreateContainerOptions::default() }), body).await?;
    docker.start_container(NAME, None).await?;
    let mut said = docker.logs(NAME, Some(LogsOptions { follow: true, stdout: true, stderr: true, ..LogsOptions::default() }));
    time::timeout(Duration::from_secs(60), async {
        while !said.try_next().await?.ok_or_else(|| io::Error::other("Docker 28.0.4 ended before it listened"))?.to_string().contains("API listen on [::]:2375") {}
        Ok::<_, Error>(())
    })
    .await
    .map_err(io::Error::from)??;
    let ports = docker.inspect_container(NAME, None).await?.network_settings.and_then(|settings| settings.ports).unwrap_or_default();
    let published = ports.get(&port).cloned().flatten().unwrap_or_default().into_iter().find_map(|published| published.host_port).ok_or_else(|| io::Error::other("Docker published no port"))?;
    let address = format!("127.0.0.1:{published}");
    let forwarded = time::timeout(Duration::from_secs(30), async {
        loop {
            match TcpStream::connect(&address).await {
                Ok(stream) => break stream,
                Err(_) => time::sleep(Duration::from_millis(200)).await,
            }
        }
    });
    let mut tcp = forwarded.await.map_err(io::Error::from)?;
    let listener = UnixListener::bind(folder.join("outdated.sock"))?;
    let relaying = async {
        let (mut unix, _) = listener.accept().await?;
        tokio::io::copy_bidirectional(&mut unix, &mut tcp).await
    };
    let older = reached(&folder.join("outdated.sock"))?;
    let (relayed, answered) = tokio::join!(relaying, older.version());
    relayed?;
    Ok(answered.map(|version| version.version.unwrap_or_default()).map_err(DriverError::from))
}

#[tokio::test]
async fn an_older_daemon_refuses_the_version_and_the_refusal_names_the_install_command() -> Result<(), Error> {
    let (docker, folder) = (reached(&socket().await?)?, TempDir::new()?);
    docker.create_image(Some(CreateImageOptions { from_image: Some(OUTDATED.to_owned()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
    let answered = outdated(&docker, folder.path()).await;
    let removed = docker.remove_container("zirbana-trial-outdated", Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await;
    let unpulled = docker.remove_image(OUTDATED, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await;
    removed?;
    unpulled?;
    let refusal = answered?.err().ok_or_else(|| io::Error::other("Docker 28.0.4 answered a request at API 1.53"))?;
    assert_eq!(
        refusal.to_string(),
        concat!(
            "client version 1.53 is too new. Maximum supported API version is 1.48, ",
            "and `curl -fsSL https://get.docker.com | sh -s -- --version 29.10.0` installs Docker 29.10.0, the release the engine pins",
        ),
        "Docker 28.0.4 refuses API 1.53 with status 400, and the engine names the command that installs the release it pins"
    );
    assert_matches!(refusal, DriverError::Outdated { message: _ }, "the refusal is the variant a Mac's guest replacement reads");
    Ok(())
}

#[test]
fn the_transport_waits_at_most_120_seconds() -> Result<(), Error> {
    let folder = TempDir::new()?;
    assert_eq!(reached(&folder.path().join("docker.sock"))?.timeout(), Duration::from_secs(120), "decision 397: every Docker call waits at most 120 seconds, `bollard`'s default");
    Ok(())
}

#[tokio::test]
async fn a_wait_on_an_exit_outlasts_the_limit() -> Result<(), Error> {
    const NAME: &str = "zirbana-trial-wait";
    let docker = reached(&socket().await?)?.with_timeout(Duration::from_secs(2));
    docker.create_image(Some(CreateImageOptions { from_image: Some(BASE.to_owned()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
    let body = ContainerCreateBody { image: Some(BASE.to_owned()), cmd: Some(vec!["sleep".to_owned(), "6".to_owned()]), ..ContainerCreateBody::default() };
    docker.create_container(Some(CreateContainerOptions { name: Some(NAME.to_owned()), ..CreateContainerOptions::default() }), body).await?;
    let waited = async {
        docker.start_container(NAME, None).await?;
        let began = Instant::now();
        let exits = docker.wait_container(NAME, Some(WaitContainerOptions { condition: "not-running".to_owned() })).try_collect::<Vec<_>>().await?;
        Ok::<_, Error>((exits.into_iter().map(|exit| exit.status_code).collect::<Vec<_>>(), began.elapsed()))
    }
    .await;
    let removed = docker.remove_container(NAME, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await;
    let (codes, waited) = waited?;
    removed?;
    assert_eq!(codes, [0], "decision 397: a wait on a container's exit answers its code under a limit of 2 seconds");
    assert!(waited > Duration::from_secs(4), "the wait lasted past the limit, {waited:?}, since the limit bounds the head of an answer and Docker sends that at once");
    Ok(())
}

#[tokio::test]
async fn a_daemon_that_never_answers_ends_at_the_limit() -> Result<(), Error> {
    let folder = TempDir::new()?;
    let listener = UnixListener::bind(folder.path().join("silent.sock"))?;
    let docker = reached(&folder.path().join("silent.sock"))?.with_timeout(Duration::from_secs(2));
    let silent = async {
        let held = listener.accept().await?;
        time::sleep(Duration::from_secs(10)).await;
        io::Result::Ok(held)
    };
    let asked = time::timeout(Duration::from_secs(8), async {
        tokio::select! {
            answered = docker.version() => answered,
            held = silent => Err(held.map_or_else(Error::from, |_| io::Error::other("the silent socket ended first").into())),
        }
    });
    let answered = asked.await.map_err(io::Error::from)?;
    assert_matches!(answered, Err(Error::RequestTimeoutError), "decision 397: a daemon that sends no answer ends the call at the limit, 2 seconds here");
    Ok(())
}
