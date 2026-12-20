use core::assert_matches;
use core::time::Duration;
use std::io::{self, ErrorKind};

use bollard::container::LogOutput;
use bollard::exec::{StartExecOptions, StartExecResults};
use bollard::query_parameters::InspectContainerOptions;
use futures::{TryStreamExt, stream};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::time;
use zirbana_docker::access::accessed;
use zirbana_docker::endpoint::reached;
use zirbana_docker::error::DockerError;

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

fn headers<'a>(head: &'a [String], name: &str) -> Vec<&'a str> {
    head.iter().filter_map(|line| line.split_once(':')).filter(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.trim()).collect()
}

#[tokio::test]
async fn docker_requests_use_versioned_origin_paths_on_separate_connections() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let listener = UnixListener::bind(&socket)?;
    let docker = reached(&socket)?;
    let serving = async {
        let mut first = BufReader::new(listener.accept().await?.0);
        let ping = request_head(&mut first).await?;
        first.get_mut().write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK").await?;
        let mut second = BufReader::new(listener.accept().await?.0);
        let inspect = request_head(&mut second).await?;
        let body = r#"{"Id":"container-from-peer","SizeRw":19}"#;
        let answer = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        second.get_mut().write_all(answer.as_bytes()).await?;
        drop(first);
        io::Result::Ok([ping, inspect])
    };
    let calling = async {
        docker.ping().await.map_err(io::Error::other)?;
        docker.inspect_container("trial-transport", Some(InspectContainerOptions { size: true })).await.map_err(io::Error::other)
    };
    let (heads, container) = time::timeout(Duration::from_secs(10), async { tokio::try_join!(serving, calling) }).await??;
    assert_eq!((container.id.as_deref(), container.size_rw), (Some("container-from-peer"), Some(19)));
    assert_eq!(heads.each_ref().map(|head| head.first().map(String::as_str)), [Some("GET /v1.57/_ping HTTP/1.1"), Some("GET /v1.57/containers/trial-transport/json?size=true HTTP/1.1")]);
    assert_eq!(heads.each_ref().map(|head| headers(head, "host")), [vec!["api.moby.localhost"], vec!["api.moby.localhost"]]);
    Ok(())
}

#[tokio::test]
async fn docker_exec_keeps_stdin_and_both_output_streams_after_upgrade() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let listener = UnixListener::bind(&socket)?;
    let docker = reached(&socket)?;
    const INPUT: &[u8; 6] = b"feed\0\n";
    let serving = async {
        let mut peer = BufReader::new(listener.accept().await?.0);
        let head = request_head(&mut peer).await?;
        let [length] = <[_; 1]>::try_from(headers(&head, "content-length")).map_err(|lengths| io::Error::other(format!("one Content-Length required, received {lengths:?}")))?;
        let mut body = vec![0; length.parse().map_err(io::Error::other)?];
        peer.read_exact(&mut body).await?;
        let config = serde_json::from_slice::<Value>(&body).map_err(io::Error::other)?;
        peer.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: tcp\r\nContent-Type: application/vnd.docker.multiplexed-stream\r\n\r\n").await?;
        let mut received = [0; INPUT.len()];
        peer.read_exact(&mut received).await?;
        peer.get_mut().write_all(b"\x02\0\0\0\0\0\0\x04err\n\x01\0\0\0\0\0\0\x07result\n").await?;
        peer.get_mut().shutdown().await?;
        io::Result::Ok((head, config, received))
    };
    let attaching = async {
        match docker.start_exec("trial-exec", Some(StartExecOptions::default())).await.map_err(io::Error::other)? {
            StartExecResults::Attached { output, mut input } => {
                input.write_all(INPUT).await?;
                input.flush().await?;
                output.try_collect::<Vec<_>>().await.map_err(io::Error::other)
            }
            StartExecResults::Detached => Err(io::Error::other("Docker detached an interactive request")),
        }
    };
    let ((head, config, received), output) = time::timeout(Duration::from_secs(10), async { tokio::try_join!(serving, attaching) }).await??;
    assert_eq!(head.first().map(String::as_str), Some("POST /v1.57/exec/trial-exec/start HTTP/1.1"));
    assert_eq!(headers(&head, "upgrade"), ["tcp"]);
    assert_eq!(config.get("Detach"), Some(&json!(false)));
    assert_eq!(config.get("Tty"), Some(&json!(false)));
    assert_eq!(&received, INPUT);
    assert_matches!(output.as_slice(), [LogOutput::StdErr { message: stderr }, LogOutput::StdOut { message: stdout }] if stderr.as_ref() == b"err\n" && stdout.as_ref() == b"result\n");
    Ok(())
}

#[tokio::test]
async fn a_stale_or_missing_configured_docker_socket_reports_its_path() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let listener = UnixListener::bind(&socket)?;
    let (connection, result) = time::timeout(Duration::from_secs(3), async { tokio::join!(listener.accept(), accessed(home.path(), &socket)) }).await?;
    drop(connection?);
    assert_matches!(result, Ok(None));
    drop(listener);
    assert_matches!(accessed(home.path(), &socket).await, Err(DockerError::Stopped { socket: reported }) if reported == socket);
    fs_err::tokio::remove_file(&socket).await?;
    assert_matches!(accessed(home.path(), &socket).await, Err(DockerError::Stopped { socket: reported }) if reported == socket);
    Ok(())
}
