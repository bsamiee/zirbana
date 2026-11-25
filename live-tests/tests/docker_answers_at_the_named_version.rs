//! The Docker transport of phase 05: the engine reaches a daemon over a Unix stream through `bollard`'s custom transport, names API 1.53 and
//! `Host: api.moby.localhost` on every request over a connection of its own, carries an upgraded call's stream, reports an older daemon's
//! refusal with the command that installs the release it pins from the script it pins (decisions 200, 202, 203, 395, and 396), names the
//! reference whose registry Docker cannot reach (decision 402), and waits at most 120 seconds for the head of an answer, so a wait on an exit,
//! whose head Docker sends at once, outlasts that limit (decision 397).
//!
//! The cases that read a socket of their own answer as a daemon would, and the socket by system and an older daemon's refusal told apart are the
//! planner's, tested in `tests/src/access.rs`.
//!
//! Docker of this computer is the daemon of the `docker` program's current context, a Lima guest's on a Mac. The older daemon is
//! `docker:28.0.4-dind`, Docker 28.0.4 at API 1.48, the release GitHub's `ubuntu-24.04` runner holds, run on that daemon as the container
//! `zirbana-trial-outdated` and reached from this computer through a Unix socket of the case's own, relayed to its published port. The case
//! removes a container of that name a killed run left before it starts, and that container and its image before it asserts. The wait runs
//! `busybox` for 6 seconds as `zirbana-trial-wait` under a limit of 2, and removes it before it asserts.

use core::pin::pin;
use core::time::Duration;
use core::{assert_matches, future};
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use bollard::errors::Error;
use bollard::exec::StartExecResults;
use bollard::models::{ContainerCreateBody, HostConfig, PortBinding};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, InspectContainerOptions, LogsOptions, RemoveContainerOptions, RemoveImageOptions, WaitContainerOptions};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_drivers::docker::{DriverError, digest, reached};

/// The socket of the daemon the `docker` program reaches.
async fn socket() -> Result<PathBuf, Error> {
    let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("docker context inspect ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    let host = str::from_utf8(&output.stdout)?.trim_end();
    Ok(PathBuf::from(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?))
}

/// Accepts one connection, reads the head of its request, writes `answer`, and returns that head with the connection, still open.
async fn answered(listener: &UnixListener, answer: &[u8]) -> io::Result<(Vec<String>, UnixStream)> {
    let mut lines = BufReader::new(listener.accept().await?.0).lines();
    let mut head = Vec::new();
    while let Some(line) = lines.next_line().await?.filter(|line| !line.is_empty()) {
        head.push(line);
    }
    let mut stream = lines.into_inner().into_inner();
    stream.write_all(answer).await?;
    Ok((head, stream))
}

#[tokio::test]
async fn every_request_names_the_version_and_the_host_over_a_connection_of_its_own() -> Result<(), Error> {
    // An answer of status 200 holding `{}`.
    const EMPTY: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
    let folder = TempDir::new()?;
    let listener = UnixListener::bind(folder.path().join("docker.sock"))?;
    let docker = reached(&folder.path().join("docker.sock"))?;
    let answering = async {
        let (first, _open) = answered(&listener, EMPTY).await?;
        let (second, _) = answered(&listener, EMPTY).await?;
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

#[tokio::test]
async fn a_registry_that_answers_no_digest_fails_naming_the_reference() -> Result<(), Error> {
    let folder = TempDir::new()?;
    let listener = UnixListener::bind(folder.path().join("docker.sock"))?;
    let docker = reached(&folder.path().join("docker.sock"))?;
    let descriptor = r#"{"Descriptor":{"mediaType":"application/vnd.oci.image.index.v1+json","size":10229},"Platforms":[]}"#;
    let answer = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{descriptor}", descriptor.len());
    let (answering, asked) =
        time::timeout(Duration::from_secs(10), async { tokio::join!(answered(&listener, answer.as_bytes()), digest(&docker, "busybox:1.37.0")) }).await.map_err(io::Error::from)?;
    answering?;
    assert_matches!(asked, Err(DriverError::Unanswered { subject }) if subject == "busybox:1.37.0", "decision 217: a tag's digest is the registry's, and an answer with none names the tag");
    Ok(())
}

#[tokio::test]
async fn a_registry_docker_cannot_reach_fails_naming_the_reference() -> Result<(), Error> {
    // A registry under `.invalid`, a name no resolver answers (RFC 6761), so Docker asks no host of anyone's.
    const IMAGE: &str = "zirbana-trial.invalid/busybox:1.37.0";
    let asked = digest(&reached(&socket().await?)?, IMAGE).await;
    // Docker 29.5.2 answers status 500 with the resolver's words, which name the address of this computer's resolver.
    assert_matches!(
        &asked,
        Err(DriverError::Registry { image, source: Error::DockerResponseServerError { status_code: 500, message: _ } }) if image == IMAGE,
        "decision 402: the driver's error names the reference whose registry `plan` cannot reach"
    );
    let words = asked.err().map(|refused| refused.to_string());
    assert_eq!(words.as_deref(), Some("Docker could not read the digest of `zirbana-trial.invalid/busybox:1.37.0` from its registry"), "the reference in the driver's words");
    Ok(())
}

#[tokio::test]
async fn an_upgraded_call_carries_its_stream_through_the_transport() -> Result<(), Error> {
    let folder = TempDir::new()?;
    let listener = UnixListener::bind(folder.path().join("docker.sock"))?;
    let docker = reached(&folder.path().join("docker.sock"))?;
    // Docker's multiplexed form: standard output, three zero bytes, and the length 2 in big-endian order, then the two bytes.
    let answer = b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n\x01\x00\x00\x00\x00\x00\x00\x02ok";
    let attaching = async {
        match docker.start_exec("zirbana-trial-exec", None).await? {
            StartExecResults::Attached { mut output, input: _ } => Ok::<_, Error>(output.try_next().await?.map(|frame| frame.into_bytes().to_vec())),
            StartExecResults::Detached => Ok(None),
        }
    };
    let (upgraded, read) = time::timeout(Duration::from_secs(10), async { tokio::join!(answered(&listener, answer), attaching) }).await.map_err(io::Error::from)?;
    let _open = upgraded?;
    assert_eq!(read?, Some(b"ok".to_vec()), "decision 202: an attached exec's stream, which Docker sends once it upgrades the connection, reaches the engine");
    Ok(())
}

#[tokio::test]
async fn docker_of_this_computer_answers_the_engine() -> Result<(), Error> {
    let docker = reached(&socket().await?)?;
    assert_eq!(docker.ping().await?, "OK", "Docker answers its ping to a request that names API 1.53 and a Host");
    Ok(())
}

#[tokio::test]
async fn an_older_daemon_refuses_the_version_and_the_refusal_names_the_install_command() -> Result<(), Error> {
    const OUTDATED: &str = "docker:28.0.4-dind";
    let (docker, folder) = (reached(&socket().await?)?, TempDir::new()?);
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    match docker.remove_container("zirbana-trial-outdated", forced()).await {
        Ok(()) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => {}
        Err(error) => return Err(error),
    }
    docker.create_image(Some(CreateImageOptions { from_image: Some(OUTDATED.to_owned()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
    // Docker 28.0.4 runs as a container of the daemon of this computer, and answers the engine through a socket relayed to its published port.
    let answered = async {
        const NAME: &str = "zirbana-trial-outdated";
        const LISTENING: &[u8] = b"API listen on [::]:2375";
        let port = "2375/tcp".to_owned();
        let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: None };
        let host_config = HostConfig { privileged: Some(true), port_bindings: Some([(port.clone(), Some(vec![binding]))].into()), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(OUTDATED.to_owned()), env: Some(vec!["DOCKER_TLS_CERTDIR=".to_owned()]), host_config: Some(host_config), ..ContainerCreateBody::default() };
        docker.create_container(Some(CreateContainerOptions { name: Some(NAME.to_owned()), ..CreateContainerOptions::default() }), body).await?;
        docker.start_container(NAME, None).await?;
        let said = docker.logs(NAME, Some(LogsOptions { follow: true, stdout: true, stderr: true, ..LogsOptions::default() }));
        let mut listening = said.try_skip_while(|said| future::ready(Ok(!said.as_ref().windows(LISTENING.len()).any(|window| window == LISTENING))));
        time::timeout(Duration::from_secs(60), listening.try_next()).await.map_err(io::Error::from)??.ok_or_else(|| io::Error::other("Docker 28.0.4 ended before it listened"))?;
        let ports = docker.inspect_container(NAME, None).await?.network_settings.and_then(|settings| settings.ports).unwrap_or_default();
        let published = ports.get(&port).cloned().flatten().unwrap_or_default().into_iter().find_map(|published| published.host_port).ok_or_else(|| io::Error::other("Docker published no port"))?;
        let address = format!("127.0.0.1:{published}");
        // Lima forwards the published port to the Mac a moment after Docker 28.0.4 listens.
        let tries = stream::repeat(()).then(async |()| {
            time::sleep(Duration::from_millis(200)).await;
            TcpStream::connect(&address).await
        });
        let refused = |tried: &io::Result<TcpStream>| future::ready(matches!(tried, Err(refusal) if matches!(refusal.kind(), ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset)));
        let forwarded = time::timeout(Duration::from_secs(30), pin!(tries.skip_while(refused)).next()).await.map_err(io::Error::from)?;
        let mut tcp = forwarded.ok_or_else(|| io::Error::other("the published port took no connection"))??;
        let listener = UnixListener::bind(folder.path().join("outdated.sock"))?;
        let relaying = async {
            let (mut unix, _) = listener.accept().await?;
            tokio::io::copy_bidirectional(&mut unix, &mut tcp).await
        };
        let older = reached(&folder.path().join("outdated.sock"))?;
        // A request that fails before it connects leaves the relay waiting, so the wait is bounded.
        let (relayed, answered) = time::timeout(Duration::from_secs(30), async { tokio::join!(relaying, older.version()) }).await.map_err(io::Error::from)?;
        relayed?;
        Ok::<_, Error>(answered.map(|version| version.version).map_err(DriverError::from))
    }
    .await;
    let removed = docker.remove_container("zirbana-trial-outdated", forced()).await;
    let unpulled = docker.remove_image(OUTDATED, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await;
    let answered = answered?;
    removed?;
    unpulled?;
    let refusal = answered.err().ok_or_else(|| io::Error::other("Docker 28.0.4 answered a request at API 1.53"))?;
    assert_eq!(
        refusal.to_string(),
        concat!(
            "client version 1.53 is too new. Maximum supported API version is 1.48, ",
            "and `curl -fsSL https://raw.githubusercontent.com/docker/docker-install/8ad27bd3ac871feabe62f1d926c4067800c1732f/install.sh -o install.sh && ",
            "echo '77f623a9f23857ebc45a50e37696fc406e3a60bda4ef17399444f792ecf8895d  install.sh' | sha256sum -c && ",
            "sudo sh install.sh --version 29.10.0` installs Docker 29.10.0, the release the engine pins",
        ),
        "decisions 200 and 203: Docker 28.0.4 refuses API 1.53 with status 400, and the engine names the pinned script, its hash, and the release it pins"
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
    // An image pinned by digest, for a container that runs a few seconds.
    const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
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
