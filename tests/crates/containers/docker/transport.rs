use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE;
use bollard::auth::DockerCredentials;
use bollard::errors::Error;
use bollard::models::ExecConfig;
use bollard::query_parameters::InspectContainerOptions;
use futures::{TryStreamExt, stream};
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use tiny_http::{Method, Response, Server};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::time;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::{Docker, DockerError, Host};
use zirbana_registry::credentials::HostCredential;
use zirbana_registry::{Credential, PinnedImage};

const IMAGE: &str = "docker.io/library/busybox@sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081";

async fn request_head(peer: &mut BufReader<impl AsyncRead + Unpin>) -> io::Result<Vec<String>> {
    let mut lines = peer.lines();
    stream::try_unfold(&mut lines, async |unread| {
        let line = unread.next_line().await?.ok_or(ErrorKind::UnexpectedEof)?;
        io::Result::Ok((!line.is_empty()).then_some((line, unread)))
    })
    .try_collect()
    .await
}

fn headers<'head>(head: &'head [String], name: &str) -> Vec<&'head str> {
    head.iter().filter_map(|line| line.split_once(':')).filter(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.trim()).collect()
}

async fn docker_request(listener: &UnixListener, expected: &str) -> io::Result<(BufReader<UnixStream>, Vec<String>)> {
    let mut peer = BufReader::new(listener.accept().await?.0);
    let head = request_head(&mut peer).await?;
    assert_eq!(head.first().map(String::as_str), Some(expected), "request line");
    assert_eq!(headers(&head, "host"), ["api.moby.localhost"], "{expected}");
    Ok((peer, head))
}

async fn json_body(peer: &mut BufReader<UnixStream>, head: &[String]) -> io::Result<Value> {
    let [length] = <[_; 1]>::try_from(headers(head, "content-length")).map_err(|lengths| io::Error::other(format!("one Content-Length required, received {lengths:?}")))?;
    let mut body = vec![0; length.parse().map_err(io::Error::other)?];
    peer.read_exact(&mut body).await?;
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&body)).map_err(io::Error::other)
}

async fn json_reply(peer: &mut UnixStream, status: &str, body: &str) -> io::Result<()> {
    let answer = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    peer.write_all(answer.as_bytes()).await?;
    peer.shutdown().await
}

#[tokio::test]
async fn docker_requests_share_a_kept_connection_and_dial_again_after_a_timeout_or_close() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let listener = UnixListener::bind(&socket)?;
    let docker = Docker::connect(Host::socket(&socket))?;
    let serving = async {
        let (mut stalled, _) = docker_request(&listener, "GET /v1.57/containers/slow-inspection/json HTTP/1.1").await?;
        assert_eq!(stalled.read(&mut [0]).await?, 0, "the request deadline closes the unanswered connection");
        let (mut first, _) = docker_request(&listener, "GET /v1.57/_ping HTTP/1.1").await?;
        first.get_mut().write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK").await?;
        assert_eq!(request_head(&mut first).await?.first().map(String::as_str), Some("GET /v1.57/containers/kept/json HTTP/1.1"), "the next request takes the idle connection");
        json_reply(first.get_mut(), "200 OK", "{}").await?;
        let (mut second, _) = docker_request(&listener, "GET /v1.57/containers/trial-transport/json?size=true HTTP/1.1").await?;
        json_reply(second.get_mut(), "200 OK", r#"{"Id":"container-from-peer","SizeRw":19}"#).await
    };
    let calling = async {
        let deadline = docker.clone().with_request_timeout(Duration::from_secs(1));
        let stalled = deadline.api().inspect_container("slow-inspection", None).await.map_err(DockerError::from);
        assert_matches!(stalled, Err(DockerError::TimedOut { subject, .. }) if subject == "/v1.57/containers/slow-inspection/json");
        docker.api().ping().await.map_err(io::Error::other)?;
        docker.api().inspect_container("kept", None).await.map_err(io::Error::other)?;
        docker.api().inspect_container("trial-transport", Some(InspectContainerOptions { size: true })).await.map_err(io::Error::other)
    };
    let (served, called) = time::timeout(Duration::from_secs(10), async { tokio::join!(serving, calling) }).await?;
    let ((), container) = (served?, called?);
    assert_eq!((container.id.as_deref(), container.size_rw), (Some("container-from-peer"), Some(19)));
    Ok(())
}

#[tokio::test]
async fn docker_exec_captures_both_streams_after_stdin_eof_and_waits_for_the_exit() -> Result<(), Box<dyn core::error::Error>> {
    const INPUT: &[u8; 6] = b"feed\0\n";
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let listener = UnixListener::bind(&socket)?;
    let docker = Docker::connect(Host::socket(&socket))?;
    let words = ["/usr/bin/processor", "one two", ""];
    let serving = async {
        let (mut create, head) = docker_request(&listener, "POST /v1.57/containers/trial-container/exec HTTP/1.1").await?;
        let create_config = json_body(&mut create, &head).await?;
        assert_eq!(create_config.get("Cmd"), Some(&json!(words)));
        for field in ["AttachStdin", "AttachStdout", "AttachStderr"] {
            assert_eq!(create_config.get(field), Some(&json!(true)), "{field}");
        }
        json_reply(create.get_mut(), "201 Created", r#"{"Id":"from-daemon"}"#).await?;
        let (mut peer, started) = docker_request(&listener, "POST /v1.57/exec/from-daemon/start HTTP/1.1").await?;
        assert_eq!(headers(&started, "upgrade"), ["tcp"]);
        let start_config = json_body(&mut peer, &started).await?;
        assert_eq!(start_config.get("Detach"), Some(&json!(false)));
        assert_eq!(start_config.get("Tty"), Some(&json!(false)));
        peer.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: tcp\r\nContent-Type: application/vnd.docker.multiplexed-stream\r\n\r\n").await?;
        let mut received = [0; INPUT.len()];
        peer.read_exact(&mut received).await?;
        assert_eq!(&received, INPUT);
        assert_eq!(peer.read(&mut [0]).await?, 0, "closing exec stdin leaves the daemon's output open");
        peer.get_mut().write_all(b"\x02\0\0\0\0\0\0\x04err\n\x01\0\0\0\0\0\0\x07result\n").await?;
        peer.get_mut().shutdown().await?;
        for answer in [r#"{"Running":true,"ExitCode":0}"#, r#"{"Running":false,"ExitCode":37}"#] {
            let (mut inspect, _) = docker_request(&listener, "GET /v1.57/exec/from-daemon/json HTTP/1.1").await?;
            json_reply(inspect.get_mut(), "200 OK", answer).await?;
        }
        io::Result::Ok(())
    };
    let capturing = async {
        let config = ExecConfig { cmd: Some(words.map(str::to_owned).into()), ..ExecConfig::default() };
        let limits = Limits { within: Duration::from_secs(5), .. };
        docker.capture("trial-container", config, Some(INPUT), limits).await.map_err(io::Error::other)
    };
    let (served, captured) = time::timeout(Duration::from_secs(10), async { tokio::join!(serving, capturing) }).await?;
    let ((), result) = (served?, captured?);
    assert_eq!((result.stdout.as_slice(), result.stderr.as_slice(), result.status), (b"result\n".as_slice(), b"err\n".as_slice(), 37));
    Ok(())
}

async fn unreachable(socket: &Path) -> Result<(), DockerError> {
    assert_matches!(Host::socket(socket).answer().await, Ok(None));
    assert_matches!(Docker::connect(Host::socket(socket))?.container("any").await, Err(DockerError::Unreachable { socket: reported, .. }) if reported == socket);
    Ok(())
}

#[tokio::test]
async fn a_stale_or_missing_configured_docker_socket_reports_its_path() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let listener = UnixListener::bind(&socket)?;
    let (connection, result) = time::timeout(Duration::from_secs(3), async { tokio::join!(listener.accept(), Host::socket(&socket).answer()) }).await?;
    drop(connection?);
    assert_matches!(result, Ok(Some(_)));
    drop(listener);
    unreachable(&socket).await?;
    fs_err::tokio::remove_file(&socket).await?;
    unreachable(&socket).await?;
    Ok(())
}

#[rstest]
#[case::basic(Credential::Password("Aladdin".to_owned(), "open sesame".into()), [Some("Aladdin"), Some("open sesame"), None])]
#[case::bearer(Credential::Bearer("fixture-bearer-scope:pull".into()), [None, None, Some("fixture-bearer-scope:pull")])]
#[tokio::test]
async fn a_signed_pull_sends_the_credential_to_docker_and_checks_the_acquired_identity(#[case] credential: Credential, #[case] expected: [Option<&str>; 3]) -> Result<(), Box<dyn core::error::Error>> {
    let image = PinnedImage { credential: Some(HostCredential { host: zirbana_registry::Host::DOCKER_HUB, credential }), ..PinnedImage::parse(IMAGE)? };
    assert_eq!(image.to_string(), format!("{IMAGE} with the credential of docker.io"));
    let shown = format!("{image:?}");
    assert!(expected.into_iter().flatten().all(|piece| !shown.contains(piece)));

    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let peer = Server::http_unix(&socket).map_err(io::Error::other)?;
    let docker = Docker::connect(Host::socket(&socket))?;
    let deadline = Duration::from_secs(8);
    let server = tokio::task::spawn_blocking(move || {
        let replies = [
            (404, r#"{"message":"No such image"}"#.to_owned()),
            (200, "{\"status\":\"Pull complete\"}\n".to_owned()),
            (200, json!({"Id": IMAGE.split_once('@').map(|(_, digest)| digest), "RepoDigests": [IMAGE]}).to_string()),
        ];
        replies
            .into_iter()
            .map(|(status, reply)| {
                let request = peer.recv_timeout(deadline)?.ok_or_else(|| io::Error::other("Docker did not request the next image operation"))?;
                let auth = request.headers().iter().find(|header| header.field.equiv("X-Registry-Auth")).map(|header| header.value.as_str().to_owned());
                let observed = (request.method().clone(), request.url().to_owned(), auth);
                request.respond(Response::from_string(reply).with_status_code(status))?;
                Ok(observed)
            })
            .collect::<io::Result<Vec<_>>>()
    });
    let (attempted, observed) = tokio::join!(tokio::time::timeout(deadline, docker.acquire(&image, None)), server);
    attempted??;
    let observed = observed??;
    let [(Method::Get, before, None), (Method::Post, pull, Some(auth)), (Method::Get, after, None)] = observed.as_slice() else {
        return Err("expected inspect, signed image creation, and verification requests".into());
    };
    let inspected = format!("/images/{IMAGE}/json");
    assert!(before.ends_with(&inspected) || before.ends_with(&inspected.replace('@', "%40")), "image inspection {before}");
    assert_eq!(after, before);
    let (path, query) = pull.split_once('?').ok_or("Docker's image creation query")?;
    assert!(path.ends_with("/images/create"), "image acquisition {path}");
    assert_eq!(url::form_urlencoded::parse(query.as_bytes()).find_map(|(key, value)| (key == "fromImage").then_some(value)).as_deref(), Some(IMAGE));
    let author = serde_path_to_error::deserialize::<_, DockerCredentials>(&mut serde_json::Deserializer::from_slice(&URL_SAFE.decode(auth)?))?;
    assert_eq!([author.username.as_deref(), author.password.as_deref(), author.registrytoken.as_deref()], expected);
    Ok(())
}

#[rstest]
#[case::too_new_a_client(400, "client version 1.53 is too new. Maximum supported API version is 1.47", true)]
#[case::another_refusal(400, "invalid filter 'labl'", false)]
#[case::another_status(500, "client version 1.53 is too new. Maximum supported API version is 1.47", false)]
fn docker_older_than_the_api_the_engine_names_is_known_by_its_refusal(#[case] status: u16, #[case] message: &str, #[case] older: bool) {
    let refusal = DockerError::from(Error::DockerResponseServerError { status_code: status, message: message.to_owned() });
    assert_eq!(matches!(refusal, DockerError::Outdated { .. }), older, "{status}: {message}");
}

#[rstest]
#[case::held_loopback_port(
    500,
    "driver failed programming external connectivity on endpoint zirbana.shop.local.postgres (8d3f0e5a7c1b2d4e6f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6): \
     Bind for 127.0.0.1:54321 failed: port is already allocated",
    Some(const { NonZero::new(54_321).unwrap() })
)]
#[case::another_status(
    400,
    "driver failed programming external connectivity on endpoint zirbana.shop.local.postgres (8d3f0e5a7c1b2d4e6f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6): \
     Bind for 127.0.0.1:54321 failed: port is already allocated",
    None
)]
#[case::port_of_another_process(
    500,
    "failed to set up container networking: driver failed programming external connectivity on endpoint zirbana.shop.local.postgres (8d3f0e5a7c1b): \
     failed to bind host port 127.0.0.1:44565/tcp: address already in use",
    Some(const { NonZero::new(44_565).unwrap() })
)]
#[case::ipv6_port_of_another_process(500, "failed to bind host port [::1]:44566/tcp: address already in use", Some(const { NonZero::new(44_566).unwrap() }))]
#[case::privileged_port(500, "failed to bind host port 0.0.0.0:80/tcp: permission denied", None)]
#[case::an_older_daemon(500, "client version 1.53 is too new. Maximum supported API version is 1.47", None)]
fn loopback_port_another_container_holds_is_named_by_dockers_refused_start(#[case] status: u16, #[case] message: &str, #[case] port: Option<NonZero<u16>>) {
    let refusal = DockerError::from(Error::DockerResponseServerError { status_code: status, message: message.to_owned() });
    let named = match refusal {
        DockerError::PortAllocated { port: held, .. } => Some(held),
        _ => None,
    };
    assert_eq!(named, port, "{status}: {message}");
}
