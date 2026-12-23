use core::assert_matches;
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::path::Path;

use bollard::models::ExecConfig;
use bollard::query_parameters::InspectContainerOptions;
use futures::{TryStreamExt, stream};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::time;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::{Docker, DockerError, Host};

mod answered;
mod lima;
mod unmanaged;

async fn request_head(peer: &mut BufReader<impl AsyncRead + Unpin>) -> io::Result<Vec<String>> {
    let mut lines = peer.lines();
    stream::try_unfold(&mut lines, async |lines| {
        let line = lines.next_line().await?.ok_or(ErrorKind::UnexpectedEof)?;
        io::Result::Ok((!line.is_empty()).then_some((line, lines)))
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
    assert_eq!(head.first().map(String::as_str), Some(expected));
    assert_eq!(headers(&head, "host"), ["api.moby.localhost"]);
    Ok((peer, head))
}

async fn json_body(peer: &mut BufReader<UnixStream>, head: &[String]) -> io::Result<Value> {
    let [length] = <[_; 1]>::try_from(headers(head, "content-length")).map_err(|lengths| io::Error::other(format!("one Content-Length required, received {lengths:?}")))?;
    let mut body = vec![0; length.parse().map_err(io::Error::other)?];
    peer.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map_err(io::Error::other)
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
    let ((), container) = time::timeout(Duration::from_secs(10), async { tokio::try_join!(serving, calling) }).await??;
    assert_eq!((container.id.as_deref(), container.size_rw), (Some("container-from-peer"), Some(19)));
    Ok(())
}

#[tokio::test]
async fn docker_exec_captures_both_streams_after_stdin_eof_and_waits_for_the_exit() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let listener = UnixListener::bind(&socket)?;
    let docker = Docker::connect(Host::socket(&socket))?;
    const INPUT: &[u8; 6] = b"feed\0\n";
    let words = ["/usr/bin/processor", "one two", ""];
    let serving = async {
        let (mut create, head) = docker_request(&listener, "POST /v1.57/containers/trial-container/exec HTTP/1.1").await?;
        let create_config = json_body(&mut create, &head).await?;
        assert_eq!(create_config.get("Cmd"), Some(&json!(words)));
        for field in ["AttachStdin", "AttachStdout", "AttachStderr"] {
            assert_eq!(create_config.get(field), Some(&json!(true)), "{field}");
        }
        json_reply(create.get_mut(), "201 Created", r#"{"Id":"from-daemon"}"#).await?;
        let (mut peer, head) = docker_request(&listener, "POST /v1.57/exec/from-daemon/start HTTP/1.1").await?;
        assert_eq!(headers(&head, "upgrade"), ["tcp"]);
        let start_config = json_body(&mut peer, &head).await?;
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
    let ((), result) = time::timeout(Duration::from_secs(10), async { tokio::try_join!(serving, capturing) }).await??;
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
