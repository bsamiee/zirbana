//! Readiness of phase 05 on real Docker: a container's `{ exec }` waited on as Docker's `healthy`, and its `{ http }` and `{ tcp }` passed by the
//! helper the planner states, run in its network namespace and read by its exit alone (decisions 47, 221, 223, 408 to 410).
//!
//! Each case declares the container `search` of the backend `zirbana-trial-<case>` with one `ready`, resolves it, and makes it as `apply`
//! will: the project's network and the container of `wanted`, named `zirbana.zirbana-trial-<case>.local.search`, from `traefik/whoami`, an image
//! with no shell that serves HTTP on port 80. A container `zirbana-trial-<case>-ports` in the same namespace serves the other port kinds of
//! `research/ready-probes.md` section 02 row [20]: 9002 accepts and closes, 9003 resets after it accepts, 9006 opens 3 seconds after its start,
//! and 9009 holds nothing. The case removes both containers and the network before it asserts. The helper removes itself, or the driver removes
//! it when the probed container exits first.

use core::error::Error;
use core::time::Duration;
use std::io;
use std::path::PathBuf;

use bollard::Docker;
use bollard::models::{ContainerCreateBody, HostConfig};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, RemoveContainerOptions};
use futures::TryStreamExt as _;
use rstest::rstest;
use tokio::process::Command;
use tokio::time;
use zirbana_document::decoded;
use zirbana_drivers::docker::probe::{Unready, ready};
use zirbana_drivers::docker::reached;
use zirbana_planner::docker::{network, wanted};
use zirbana_planner::probe::helper;
use zirbana_resolver::{Os, resolved};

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

/// The socket of the daemon the `docker` program reaches.
async fn socket() -> Result<PathBuf, Box<dyn Error>> {
    let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("docker context inspect ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    let host = str::from_utf8(&output.stdout)?.trim_end();
    Ok(PathBuf::from(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?))
}

/// Makes the container `search` of backend `zirbana-trial-<case>` whose `keep.ready` is `ready`, with the server of the other ports in its
/// namespace, waits on its gate while `stopped` runs beside it, and removes all it made.
async fn gated(docker: &Docker, case: &str, stated: &str, stopped: bool) -> Result<Gate, Box<dyn Error>> {
    let backend = format!("zirbana-trial-{case}");
    let document =
        format!(r#"{{"schema":"{}","backend":"{backend}","local":{{"containers":[{{"id":"container:search","image":"{WHOAMI}","keep":{{"ready":{stated}}}}}]}}}}"#, env!("CARGO_PKG_VERSION"));
    let document = decoded(document.as_bytes())?;
    let resources = resolved(&document, Os::Linux).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    let [container] = <[_; 1]>::try_from(resources.containers).map_err(|containers| io::Error::other(format!("{} containers where one is declared", containers.len())))?;
    let wanted = wanted(&document.backend, &container, Os::Linux, "unread")?;
    let ports = format!("{backend}-ports");
    let script = "nc -lk -p 9002 -e true & socat TCP-LISTEN:9003,fork,reuseaddr,linger=0 EXEC:true & sleep 3; exec nc -lk -p 9006 -e true";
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
        let stopping = async {
            if stopped {
                time::sleep(Duration::from_secs(2)).await;
                docker.stop_container(&wanted.name, None).await?;
            }
            Ok::<_, bollard::errors::Error>(())
        };
        let (gate, halted) = tokio::join!(ready(docker, &wanted, helper(&document.backend, &container)), stopping);
        halted?;
        Ok::<_, Box<dyn Error>>(gate)
    };
    let gate = made.await;
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    let removed = (docker.remove_container(&ports, forced()).await, docker.remove_container(&wanted.name, forced()).await, docker.remove_network(&network(&document.backend).name).await);
    let gate = gate?;
    removed.0?;
    removed.1?;
    removed.2?;
    match gate {
        Ok(()) => Ok(Gate::Ready),
        Err(Unready::Failed { code }) => Ok(Gate::Failed(code)),
        Err(Unready::Exited) => Ok(Gate::Exited),
        Err(Unready::Unhealthy(_)) => Ok(Gate::Unhealthy),
        Err(Unready::Driver(error)) => Err(error.into()),
    }
}

#[rstest]
#[case::tcp_open("ready-tcp-open", r#"{"tcp":80,"within":"10s"}"#, false, Gate::Ready)]
#[case::tcp_accepts_and_closes("ready-tcp-closes", r#"{"tcp":9002,"within":"10s"}"#, false, Gate::Ready)]
#[case::tcp_resets("ready-tcp-resets", r#"{"tcp":9003,"within":"10s"}"#, false, Gate::Ready)]
#[case::tcp_opens_late("ready-tcp-late", r#"{"tcp":9006,"within":"10s"}"#, false, Gate::Ready)]
// The loop's own `exit 1` once `within` ends (decision 409).
#[case::tcp_holds_nothing("ready-tcp-nothing", r#"{"tcp":9009,"within":"3s"}"#, false, Gate::Failed(1))]
#[case::http_answers("ready-http-answers", r#"{"http":":80/health","within":"10s"}"#, false, Gate::Ready)]
// curl's 7, a refused connection, after its last retry (decision 408).
#[case::http_refused("ready-http-refused", r#"{"http":":9009/health","within":"3s"}"#, false, Gate::Failed(7))]
// curl's 56, a reset, from a port that accepts and closes with the request unread (`research/ready-probes.md` section 02 row [22]).
#[case::http_unanswered("ready-http-unanswered", r#"{"http":":9002/health","within":"3s"}"#, false, Gate::Failed(56))]
// The helper outlives the namespace it probes, so the driver removes it once the probed container exits (decision 410).
#[case::probed_exits("ready-probed-exits", r#"{"tcp":9009,"within":"60s"}"#, true, Gate::Exited)]
// `CMD` runs the image's own program with no shell (decision 221).
#[case::exec_healthy("ready-exec-healthy", r#"{"exec":["/whoami","-h"],"within":"10s"}"#, false, Gate::Ready)]
#[case::exec_unhealthy("ready-exec-unhealthy", r#"{"exec":["/whoami","--refused"],"within":"3s"}"#, false, Gate::Unhealthy)]
#[tokio::test]
async fn a_started_container_is_ready_once_its_probe_passes(#[case] case: &str, #[case] stated: &str, #[case] stopped: bool, #[case] gate: Gate) -> Result<(), Box<dyn Error>> {
    let docker = reached(&socket().await?)?;
    for image in [WHOAMI, PORTS] {
        docker.create_image(Some(CreateImageOptions { from_image: Some(image.to_owned()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
    }
    assert_eq!(Box::pin(gated(&docker, case, stated, stopped)).await?, gate, "gate of `{{ ready: {stated} }}`");
    Ok(())
}
