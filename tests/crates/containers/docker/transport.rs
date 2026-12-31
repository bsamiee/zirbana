use core::future::{pending, ready};
use core::{assert_matches, error::Error, time::Duration};
use std::io;

use axum::routing::{MethodRouter, get};
use axum::{Json, Router};
use bollard::errors::Error::DockerResponseServerError;
use bollard::models::{ContainerInspectResponse, ContainerState, ContainerStateStatusEnum};
use itertools::iproduct;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use tokio::{net::UnixListener, time::timeout};
use tokio_util::task::AbortOnDropHandle;
use zirbana_docker::containers::{Container, StartFailure};
use zirbana_docker::{ConnectionError, Docker, DockerError, Host};
use zirbana_docker_tests::serve;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) struct Daemon {
    pub(super) docker: Docker,
    _home: TempDir,
    _serving: AbortOnDropHandle<io::Result<()>>,
}

pub(super) fn daemon(router: Router) -> Result<Daemon, Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let serving = serve(&socket, router)?;
    Ok(Daemon { docker: Docker::connect(Host::socket(&socket))?, _home: home, _serving: serving })
}

fn running(id: &'static str) -> MethodRouter { get(async move || Json(json!({ "Id": id, "State": { "Status": "running" } }))) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_timeout_identifies_the_stalled_request_and_allows_the_next_request() -> Result<(), Box<dyn Error>> {
    let served = daemon(Router::new().route("/{version}/containers/stalled/json", get(pending::<String>)).route("/{version}/containers/next/json", running("next")))?;
    let refused = served.docker.clone().with_request_timeout(Duration::from_millis(200)).container("stalled").await;
    assert_matches!(refused, Err(DockerError::TimedOut { subject, .. }) if subject.ends_with("/containers/stalled/json"));
    assert_eq!(served.docker.container("next").await?.map(|held| held.id).as_deref(), Some("next"));
    Ok(())
}

#[tokio::test]
async fn a_closed_fence_blocks_writes_and_allows_reads() -> Result<(), Box<dyn Error>> {
    let served = daemon(Router::new().route("/{version}/containers/web/json", running("web")))?;
    let docker = served.docker.clone().fenced(|| Box::pin(ready(Err(io::Error::other("the claim ended")))));
    assert_matches!(docker.stop("web").await, Err(DockerError::Fenced(reason)) if reason.to_string() == "the claim ended");
    assert_eq!(docker.container("web").await?.map(|held| held.id).as_deref(), Some("web"));
    Ok(())
}

#[rstest]
#[case::asked_once(async |host: Host| host.answer(Duration::ZERO).await)]
#[case::awaited(async |host: Host| host.answer(Duration::from_secs(20)).await)]
#[tokio::test(start_paused = true)]
async fn an_engine_that_accepts_and_never_answers_holds_nobody_for_ever(#[case] reach: impl AsyncFnOnce(Host) -> Result<Docker, DockerError>) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let _listener = UnixListener::bind(&socket)?;
    let reaching = reach(Host::socket(&socket));
    assert_matches!(timeout(Duration::from_mins(1), reaching).await?, Err(DockerError::TimedOut { .. }));
    Ok(())
}

#[tokio::test]
async fn stopped_engines_report_the_missing_or_stale_socket() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let [stale, missing] = ["stale.sock", "missing.sock"].map(|name| home.path().join(name));
    drop(UnixListener::bind(&stale)?);
    for (socket, patience) in iproduct!([&stale, &missing], [Duration::ZERO, Duration::from_millis(50)]) {
        let refused = Host::socket(socket).answer(patience).await.err().ok_or("a stopped engine answered")?;
        assert!(refused.is_stopped(), "{refused:?}");
        assert_matches!(refused, DockerError::Unreachable(ConnectionError { socket: reported, .. }) if *reported == **socket);
    }
    Ok(())
}

#[rstest]
#[case::volume(
    "error while mounting volume '/volumes/orders/_data': failed to mount local volume: mount /srv/disks/orders:/volumes/orders/_data, flags: 0x1000: no such file or directory",
    Some(StartFailure::Volume { device: "/srv/disks/orders".into() })
)]
#[case::network("failed to set up container networking: network 8f2c0d not found", Some(StartFailure::Network))]
#[case::command("failed to create task for container: exec: \"serve\": executable file not found in $PATH", None)]
#[case::none("", None)]
fn a_failed_start_names_what_docker_could_not_provide(#[case] error: &str, #[case] expected: Option<StartFailure>) -> Result<(), DockerError> {
    let state = ContainerState { status: Some(ContainerStateStatusEnum::CREATED), error: Some(error.to_owned()), ..ContainerState::default() };
    let container = Container::try_from(ContainerInspectResponse { id: Some("web".to_owned()), state: Some(state), ..ContainerInspectResponse::default() })?;
    assert_eq!(container.start_failure(), expected, "{error}");
    Ok(())
}

#[test]
fn an_outdated_engine_differs_from_a_rejected_request() {
    let refused = |message: &str| DockerError::from(DockerResponseServerError { status_code: 400, message: message.to_owned() });
    assert_matches!(refused("client version 1.53 is too new. Maximum supported API version is 1.47"), DockerError::Outdated { .. });
    assert_matches!(refused("invalid filter 'labl'"), DockerError::Engine(_));
}
