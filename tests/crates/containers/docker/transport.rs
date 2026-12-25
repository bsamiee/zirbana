use core::assert_matches;
use core::time::Duration;

use bollard::errors::Error;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use zirbana_docker::{ConnectionError, Docker, DockerError, Host};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_request_past_its_limit_is_named_and_the_next_one_is_answered() -> Result<(), Box<dyn core::error::Error>> {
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
    let (served, answered) = tokio::join!(serving, calling);
    served?;
    assert_eq!(answered?.and_then(|held| held.id).as_deref(), Some("next"));
    Ok(())
}

#[tokio::test]
async fn an_engine_that_does_not_run_is_absent_and_a_call_to_it_names_its_socket() -> Result<(), Box<dyn core::error::Error>> {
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

#[rstest]
#[case::too_new_a_client("client version 1.53 is too new. Maximum supported API version is 1.47", true)]
#[case::another_refusal("invalid filter 'labl'", false)]
fn an_engine_older_than_its_client_is_told_from_one_that_refuses(#[case] message: &str, #[case] older: bool) {
    let refusal = DockerError::from(Error::DockerResponseServerError { status_code: 400, message: message.to_owned() });
    assert_eq!(matches!(refusal, DockerError::Outdated { .. }), older, "{message}");
}
