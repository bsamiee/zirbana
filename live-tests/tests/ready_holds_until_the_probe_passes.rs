//! Readiness of phase 05 on real Docker: a container's `{ exec }` waited on as Docker's `healthy`, and its `{ http }` and `{ tcp }` passed by the
//! helper the planner states, run in its network namespace and read by its exit alone (decisions 47, 221, 223, 408 to 411), a container that exits
//! before it is ready failing its gate at once.
//!
//! Each case declares the container `search` of the backend `zirbana-trial-<case>` with one `ready`, resolves it, and makes it as `apply`
//! will: the project's network and the container of `wanted`, named `zirbana.zirbana-trial-<case>.local.search`, from `traefik/whoami`, an image
//! with no shell that serves HTTP on port 80. A container `zirbana-trial-<case>-ports` in the same namespace serves the other port kinds of
//! `research/ready-probes.md` section 02 row [20]: 9002 accepts and closes, 9003 resets after it accepts, 9005 answers 503 with a `Retry-After`
//! of 30 seconds, 9006 opens 3 seconds after its start, and 9009 holds nothing. The case removes both containers and the network before it asserts. The driver removes the helper on every path out
//! of its start.

use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;

use bollard::Docker;
use bollard::models::{ContainerCreateBody, HostConfig};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, ListContainersOptions, RemoveContainerOptions};
use futures::TryStreamExt as _;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _};
use rstest::rstest;
use tokio::process::Command;
use tokio::time;
use zirbana_document::{DocumentError, decoded};
use zirbana_drivers::docker::probe::{Unready, ready};
use zirbana_drivers::docker::{DriverError, reached};
use zirbana_planner::docker::{network, wanted};
use zirbana_resolver::resolved;
use zirbana_types::Os;

/// `traefik/whoami` by the digest Docker Hub served on 2026-11-24.
const WHOAMI: &str = "traefik/whoami@sha256:c4717a8d1f0134a7444e24f881160e033991f23027c6c5a9a3f8fd22e70d1d44";
/// `alpine/socat` by the digest Docker Hub served on 2026-11-24, holding `BusyBox`'s `sh` and `nc` beside `socat`.
const PORTS: &str = "alpine/socat@sha256:5aa280c6fc5bee94dbd2bbdf2a58d30f50396eaa110be84b03636945b157ae68";

/// What a started container's gate answered, each failure by its kind.
#[derive(Debug, PartialEq, Eq)]
enum Gate {
    Ready,
    Failed(i64),
    Exited,
    Unhealthy,
}

/// When a case stops the probed container.
#[derive(Debug, Clone, Copy)]
enum Stop {
    Never,
    /// Before its gate, so its helper cannot join its namespace.
    Before,
    /// Two seconds into its gate.
    During,
}

/// What a case fails at before it asserts.
#[derive(Debug, thiserror::Error)]
enum Ungated {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Wanted(#[from] serde_json::Error),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("the gate failed more than once: {0:?}")]
    Several(NEVec<DriverError>),
}

/// The socket of the daemon the `docker` program reaches.
async fn socket() -> io::Result<PathBuf> {
    let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("docker context inspect ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    let host = str::from_utf8(&output.stdout).map_err(io::Error::other)?.trim_end();
    Ok(PathBuf::from(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?))
}

/// Makes the container `search` of backend `zirbana-trial-<case>` whose `keep.ready` is `ready`, with the server of the other ports in its
/// namespace, stops it as `stop` states, waits on its gate, and removes all it made, answering the gate and how many helpers Docker still
/// held in that namespace once it ended.
async fn gated(docker: &Docker, case: &str, stated: &str, stop: Stop) -> Result<(Gate, usize), Ungated> {
    let backend = format!("zirbana-trial-{case}");
    let document =
        format!(r#"{{"schema":"{}","backend":"{backend}","local":{{"containers":[{{"id":"container:search","image":"{WHOAMI}","keep":{{"ready":{stated}}}}}]}}}}"#, env!("CARGO_PKG_VERSION"));
    let document = decoded(document.as_bytes())?;
    let resources = resolved(&document, Os::Linux).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    let [container] = <[_; 1]>::try_from(resources.containers).map_err(|containers| io::Error::other(format!("{} containers where one is declared", containers.len())))?;
    let wanted = wanted(&document.backend, &container, ContainerCreateBody::default(), Os::Linux, "unread", None)?;
    // The helper's image by its pin, which a plan pulls before its create.
    if let Some(pin) = wanted.helper.as_ref().and_then(|helper| helper.image.clone()) {
        docker.create_image(Some(CreateImageOptions { from_image: Some(pin), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
    }
    let ports = format!("{backend}-ports");
    let script = concat!(
        r"nc -lk -p 9002 -e true & nc -lk -p 9005 -e printf 'HTTP/1.1 503 Service Unavailable\r\nRetry-After: 30\r\nContent-Length: 0\r\nConnection: close\r\n\r\n' & ",
        "socat TCP-LISTEN:9003,fork,reuseaddr,linger=0 EXEC:true & sleep 3; exec nc -lk -p 9006 -e true",
    );
    let server = ContainerCreateBody {
        image: Some(PORTS.to_owned()),
        entrypoint: Some(vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()]),
        host_config: Some(HostConfig { network_mode: Some(format!("container:{}", wanted.name)), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let made = async {
        docker.create_network(network(&document.backend)).await?;
        docker.create_container(Some(CreateContainerOptions { name: Some(wanted.name.clone()), ..CreateContainerOptions::default() }), wanted.body.clone()).await?;
        docker.start_container(&wanted.name, None).await?;
        docker.create_container(Some(CreateContainerOptions { name: Some(ports.clone()), ..CreateContainerOptions::default() }), server).await?;
        docker.start_container(&ports, None).await?;
        let stopped = || docker.stop_container(&wanted.name, None);
        if matches!(stop, Stop::Before) {
            stopped().await?;
        }
        let stopping = async {
            if matches!(stop, Stop::During) {
                time::sleep(Duration::from_secs(2)).await;
                stopped().await?;
            }
            Ok::<_, bollard::errors::Error>(())
        };
        let (gate, halted) = tokio::join!(ready(docker, &wanted), stopping);
        halted?;
        // Docker names a namespace of another container by that container's id.
        let namespace = format!("container:{}", docker.inspect_container(&wanted.name, None).await?.id.ok_or_else(|| io::Error::other("Docker named no id"))?);
        let probes = HashMap::from([("label".to_owned(), vec!["zirbana.project=probe".to_owned()])]);
        let helpers = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(probes), ..ListContainersOptions::default() })).await?;
        let left = helpers.iter().filter(|helper| helper.host_config.as_ref().and_then(|host| host.network_mode.as_deref()) == Some(namespace.as_str())).count();
        Ok::<_, Ungated>((gate, left))
    };
    let gate = made.await;
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    let removed = (docker.remove_container(&ports, forced()).await, docker.remove_container(&wanted.name, forced()).await, docker.remove_network(&network(&document.backend).name).await);
    let (gate, left) = gate?;
    removed.0?;
    removed.1?;
    removed.2?;
    let failure = match gate {
        Ok(()) => return Ok((Gate::Ready, left)),
        Err(failures) if failures.len() > NonZero::<usize>::MIN => return Err(Ungated::Several(failures)),
        Err(failures) => failures.into_nonempty_iter().next().0,
    };
    match failure {
        DriverError::Unready { name: _, reason: Unready::Failed { code } } => Ok((Gate::Failed(code), left)),
        DriverError::Unready { name: _, reason: Unready::Exited } => Ok((Gate::Exited, left)),
        DriverError::Unready { name: _, reason: Unready::Unhealthy } => Ok((Gate::Unhealthy, left)),
        error @ (DriverError::Outdated { message: _ }
        | DriverError::Moved { image: _, digest: _ }
        | DriverError::Unreproduced { built: _, pinned: _ }
        | DriverError::Registry { image: _, source: _ }
        | DriverError::Unanswered { subject: _ }
        | DriverError::Record { file: _, source: _ }
        | DriverError::Renewal(_)
        | DriverError::Fetch(_)
        | DriverError::Ended { command: _, status: _ }
        | DriverError::Unreached { socket: _, source: _ }
        | DriverError::Stopped { socket: _ }
        | DriverError::Refused { socket: _, source: _ }
        | DriverError::Nameless { uid: _ }
        | DriverError::Io(_)
        | DriverError::Docker(_)) => Err(error.into()),
    }
}

#[rstest]
#[case::tcp_open("ready-tcp-open", r#"{"tcp":80,"within":"10s"}"#, Stop::Never, Gate::Ready)]
#[case::tcp_accepts_and_closes("ready-tcp-closes", r#"{"tcp":9002,"within":"10s"}"#, Stop::Never, Gate::Ready)]
#[case::tcp_resets("ready-tcp-resets", r#"{"tcp":9003,"within":"10s"}"#, Stop::Never, Gate::Ready)]
#[case::tcp_opens_late("ready-tcp-late", r#"{"tcp":9006,"within":"10s"}"#, Stop::Never, Gate::Ready)]
// The loop's own `exit 1` once `within` ends (decision 409).
#[case::tcp_holds_nothing("ready-tcp-nothing", r#"{"tcp":9009,"within":"3s"}"#, Stop::Never, Gate::Failed(1))]
#[case::http_answers("ready-http-answers", r#"{"http":":80/health","within":"10s"}"#, Stop::Never, Gate::Ready)]
// curl's 7, a refused connection, after its last retry (decision 408).
#[case::http_refused("ready-http-refused", r#"{"http":":9009/health","within":"3s"}"#, Stop::Never, Gate::Failed(7))]
// curl's 22 for an answer of 503 whose `Retry-After` outlasts `within`, which curl's own retries passed with exit 0 (`quay.io/curl/curl` 8.23.0,
// 2026-11-25).
#[case::http_unavailable("ready-http-unavailable", r#"{"http":":9005/health","within":"3s"}"#, Stop::Never, Gate::Failed(22))]
// curl's 56, a reset, from a port that accepts and closes with the request unread (`research/ready-probes.md` section 02 row [22]).
#[case::http_unanswered("ready-http-unanswered", r#"{"http":":9002/health","within":"3s"}"#, Stop::Never, Gate::Failed(56))]
// A helper cannot join the namespace of a container that is not running, Docker's conflict (moby `daemon/container_operations.go:991-993`),
// which finds the probed container exited (decisions 223 and 411), and the driver removes the helper whose start failed.
#[case::probed_stopped_first("ready-probed-stopped", r#"{"tcp":80,"within":"10s"}"#, Stop::Before, Gate::Exited)]
// The helper outlives the namespace it probes, so the driver removes it once the probed container exits (decision 410).
#[case::probed_exits("ready-probed-exits", r#"{"tcp":9009,"within":"60s"}"#, Stop::During, Gate::Exited)]
// `CMD` runs the image's own program with no shell (decision 221).
#[case::exec_healthy("ready-exec-healthy", r#"{"exec":["/whoami","-h"],"within":"10s"}"#, Stop::Never, Gate::Ready)]
#[case::exec_unhealthy("ready-exec-unhealthy", r#"{"exec":["/whoami","--refused"],"within":"3s"}"#, Stop::Never, Gate::Unhealthy)]
// A container that exits before it is healthy fails its gate at once, where waiting out the 60 seconds of `within` would read it unhealthy
// (decision 411).
#[case::exec_exited("ready-exec-exited", r#"{"exec":["/whoami","-h"],"within":"60s"}"#, Stop::Before, Gate::Exited)]
#[tokio::test]
async fn a_started_container_is_ready_once_its_probe_passes(#[case] case: &str, #[case] stated: &str, #[case] stop: Stop, #[case] gate: Gate) -> Result<(), Box<dyn Error>> {
    let docker = reached(&socket().await?)?;
    for image in [WHOAMI, PORTS] {
        docker.create_image(Some(CreateImageOptions { from_image: Some(image.to_owned()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
    }
    assert_eq!(Box::pin(gated(&docker, case, stated, stop)).await?, (gate, 0), "gate of `{{ ready: {stated} }}`, and no helper left in its namespace");
    Ok(())
}
