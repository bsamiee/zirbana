use core::{assert_matches, error::Error, future::ready, time::Duration};
use std::io;

use bollard::errors::Error::DockerResponseServerError;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::{net::UnixListener, time::timeout};
use zirbana_docker::{ConnectionError, Docker, DockerError, Host};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn listen() -> Result<(TempDir, UnixListener, Docker), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    Ok((home, UnixListener::bind(&socket)?, Docker::connect(Host::socket(&socket))?))
}

async fn reply(listener: &UnixListener, id: &str) -> io::Result<()> {
    let (mut connection, _) = listener.accept().await?;
    connection.read_buf(&mut Vec::with_capacity(4096)).await?;
    let body = format!(r#"{{"Id":"{id}"}}"#);
    connection.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_timeout_identifies_the_stalled_request_and_allows_the_next_request() -> Result<(), Box<dyn Error>> {
    let (_home, listener, docker) = listen()?;
    let serving = async {
        let (mut stalled, _) = listener.accept().await?;
        stalled.read_to_end(&mut Vec::new()).await?;
        reply(&listener, "next").await
    };
    let calling = async {
        let refused = docker.clone().with_request_timeout(Duration::from_millis(200)).container("stalled").await;
        assert_matches!(refused, Err(DockerError::TimedOut { subject, .. }) if subject.ends_with("/containers/stalled/json"));
        docker.container("next").await
    };
    let (served, answered) = timeout(Duration::from_secs(20), async { tokio::join!(serving, calling) }).await?;
    served?;
    assert_eq!(answered?.and_then(|held| held.id).as_deref(), Some("next"));
    Ok(())
}

#[tokio::test]
async fn a_closed_fence_blocks_writes_and_allows_reads() -> Result<(), Box<dyn Error>> {
    let (_home, listener, docker) = listen()?;
    let docker = docker.fenced(|| Box::pin(ready(Err("the claim ended".into())))).with_request_timeout(Duration::from_secs(10));
    let calling = async {
        assert_matches!(docker.stop("web").await, Err(DockerError::Fenced(reason)) if reason.to_string() == "the claim ended");
        docker.container("web").await
    };
    let (served, read) = timeout(Duration::from_secs(20), async { tokio::join!(reply(&listener, "web"), calling) }).await?;
    served?;
    assert_eq!(read?.and_then(|held| held.id).as_deref(), Some("web"));
    Ok(())
}

#[tokio::test]
async fn stopped_engines_report_the_missing_or_stale_socket() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let [stale, missing] = ["stale.sock", "missing.sock"].map(|name| home.path().join(name));
    drop(UnixListener::bind(&stale)?);
    for socket in [&stale, &missing] {
        assert_matches!(Host::socket(socket).answer().await, Err(refused) if refused.is_stopped() && refused.to_string().contains(&socket.display().to_string()));
        assert_matches!(
            Docker::connect(Host::socket(socket))?.container("any").await,
            Err(DockerError::Unreachable(ConnectionError::Socket { socket: reported, .. })) if reported == *socket
        );
    }
    Ok(())
}

#[test]
fn an_outdated_engine_differs_from_a_rejected_request() {
    let refused = |message: &str| DockerError::from(DockerResponseServerError { status_code: 400, message: message.to_owned() });
    assert_matches!(refused("client version 1.53 is too new. Maximum supported API version is 1.47"), DockerError::Outdated { .. });
    assert_matches!(refused("invalid filter 'labl'"), DockerError::Engine(_));
}
