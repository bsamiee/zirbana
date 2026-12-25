use core::assert_matches;
use core::error::Error;
use core::future::ready;
use core::time::Duration;

use bollard::errors::Error::DockerResponseServerError;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio::time::timeout;
use zirbana_docker::{ConnectionError, Docker, DockerError, Host};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_request_past_its_limit_is_named_and_the_next_one_is_answered() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let listener = UnixListener::bind(&socket)?;
    let docker = Docker::connect(Host::socket(&socket))?;
    let serving = async {
        let (mut stalled, _) = listener.accept().await?;
        stalled.read_to_end(&mut Vec::new()).await?;
        let (mut next, _) = listener.accept().await?;
        next.read_buf(&mut Vec::with_capacity(4096)).await?;
        next.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\n\r\n{\"Id\":\"next\"}").await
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
async fn a_closed_fence_keeps_every_write_from_the_engine_and_lets_reads_pass() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let listener = UnixListener::bind(&socket)?;
    let docker = Docker::connect(Host::socket(&socket))?.fenced(|| Box::pin(ready(Err("the claim ended".into())))).with_request_timeout(Duration::from_secs(10));
    let serving = async {
        let (mut reading, _) = listener.accept().await?;
        reading.read_buf(&mut Vec::with_capacity(4096)).await?;
        reading.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n{\"Id\":\"web\"}").await
    };
    let calling = async {
        assert_matches!(docker.stop("web").await, Err(DockerError::Fenced(reason)) if reason.to_string() == "the claim ended");
        docker.container("web").await
    };
    let (served, read) = timeout(Duration::from_secs(20), async { tokio::join!(serving, calling) }).await?;
    served?;
    assert_eq!(read?.and_then(|held| held.id).as_deref(), Some("web"));
    Ok(())
}

#[tokio::test]
async fn an_engine_that_does_not_run_is_absent_and_a_call_to_it_names_its_socket() -> Result<(), Box<dyn Error>> {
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
fn an_engine_older_than_its_client_is_told_from_one_that_refuses() {
    let refused = |message: &str| DockerError::from(DockerResponseServerError { status_code: 400, message: message.to_owned() });
    assert_matches!(refused("client version 1.53 is too new. Maximum supported API version is 1.47"), DockerError::Outdated { .. });
    assert_matches!(refused("invalid filter 'labl'"), DockerError::Engine(_));
}
