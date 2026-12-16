use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};
use std::io;

use bollard::models::{ContainerCreateBody, HostConfig, RestartPolicy, RestartPolicyNameEnum};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, ListContainersOptions, RemoveContainerOptions};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _};
use rstest::rstest;
use tokio::time;
use zirbana_docker::{Change, Docker, DockerError, Label, PIN, Project, Unready, Wanted, changed, labels, network, observe_daemon, reached, wanted};
use zirbana_document::{DocumentError, Os, Probe, decoded};
use zirbana_image::{AuthConfig, Authenticated, ImageError, resolve_images};
use zirbana_plan::resolved;

use crate::support::endpoint::guested;

const WHOAMI: &str = "traefik/whoami@sha256:c4717a8d1f0134a7444e24f881160e033991f23027c6c5a9a3f8fd22e70d1d44";
const PORTS: &str = "alpine/socat@sha256:5aa280c6fc5bee94dbd2bbdf2a58d30f50396eaa110be84b03636945b157ae68";

#[derive(Debug, PartialEq, Eq)]
enum Gate {
    Ready,
    Failed(i64),
    Unready(Unready),
}

#[derive(Debug, Clone, Copy)]
enum Stop {
    Never,
    Before,
    During,
    Restarts,
}

#[derive(Debug, thiserror::Error)]
enum Ungated {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Api(#[from] bollard::errors::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("the gate failed more than once: {0:?}")]
    Several(NEVec<DockerError>),
    #[error("`images` gave no image of `{0}`")]
    Imageless(oci_spec::distribution::Reference),
}

async fn gated(docker: &Docker, case: &str, stated: &str, stop: Stop) -> Result<(Gate, usize), Ungated> {
    let backend = format!("zirbana-trial-{case}");
    let document =
        format!(r#"{{"schema":"{}","backend":"{backend}","local":{{"containers":[{{"id":"container:search","image":"{WHOAMI}","keep":{{"ready":{stated}}}}}]}}}}"#, env!("CARGO_PKG_VERSION"));
    let document = decoded(document.as_bytes())?;
    let resources = resolved(&document, Os::Linux).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    let [container] = <[_; 1]>::try_from(resources.containers).map_err(|containers| io::Error::other(format!("{} containers where one is declared", containers.len())))?;
    let project = Project::Fixture { label: backend.parse().map_err(io::Error::other)?, own: None };
    let pinned = container.image.digest().ok_or_else(|| io::Error::other("the declared image names no digest"))?;
    let unread = Authenticated::Anonymous { digest: pinned.parse().map_err(io::Error::other)? };
    let answered = resolve_images([(&container.image, &unread)], Ok(AuthConfig::default()))?;
    let declared = wanted(
        &project,
        &container,
        observe_daemon(docker).await?.gateway,
        &answered.get(&container.image).ok_or_else(|| Ungated::Imageless(container.image.clone()))?.selector(),
        Timestamp::now(),
        &[],
        &BTreeMap::new(),
    )?;
    let sessioned = declared.body.labels.clone().into_iter().flatten().chain(labels(&project)).collect();
    let declared = Wanted { body: ContainerCreateBody { labels: Some(sessioned), ..declared.body }, ..declared };
    let wanted = match stop {
        Stop::Before => {
            let never = RestartPolicy { name: Some(RestartPolicyNameEnum::NO), maximum_retry_count: None };
            let host_config = HostConfig { restart_policy: Some(never), ..declared.body.host_config.clone().unwrap_or_default() };
            let body = ContainerCreateBody { cmd: Some(vec!["--refused".to_owned()]), host_config: Some(host_config), ..declared.body.clone() };
            Wanted { body, ..declared }
        }
        Stop::Restarts => {
            let script = "[ -e /tmp/ran ] && exec nc -lk -p 9010 -e true; touch /tmp/ran; sleep 2; exit 1";
            let entrypoint = Some(["sh", "-c", script].map(str::to_owned).to_vec());
            Wanted { body: ContainerCreateBody { image: Some(PORTS.to_owned()), entrypoint, cmd: None, ..declared.body.clone() }, ..declared }
        }
        Stop::Never | Stop::During => declared,
    };
    let needs_probe_image = wanted.gate.as_ref().is_some_and(|gate| match gate.probe {
        Probe::Http(_) | Probe::Tcp(_) => true,
        Probe::Exec(_) => false,
    });
    futures::future::OptionFuture::from(
        needs_probe_image.then(|| docker.create_image(Some(CreateImageOptions { from_image: Some(PIN.to_owned()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>()),
    )
    .await
    .transpose()?;
    let ports = format!("{backend}-ports");
    let script = concat!(
        r"nc -lk -p 9002 -e true & nc -lk -p 9005 -e printf 'HTTP/1.1 503 Service Unavailable\r\nRetry-After: 30\r\nContent-Length: 0\r\nConnection: close\r\n\r\n' & ",
        "socat TCP-LISTEN:9003,fork,reuseaddr,linger=0 EXEC:true & sleep 3; exec nc -lk -p 9006 -e true",
    );
    let server = ContainerCreateBody {
        image: Some(PORTS.to_owned()),
        entrypoint: Some(vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()]),
        labels: Some(labels(&project)),
        host_config: Some(HostConfig { network_mode: Some(format!("container:{}", wanted.name)), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let held = async |running: bool| {
        let tries = stream::repeat(()).filter_map(async |()| match docker.inspect_container(&wanted.name, None).await {
            Ok(inspected) if !running || inspected.state.as_ref().and_then(|state| state.running) == Some(true) => Some(Ok(())),
            Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => {
                time::sleep(Duration::from_millis(100)).await;
                None
            }
            Err(error) => Some(Err(error)),
        });
        core::pin::pin!(tries).select_next_some().await
    };
    let serving = async {
        time::timeout(Duration::from_secs(30), held(!matches!(stop, Stop::Before))).await.map_err(io::Error::from)??;
        docker.create_container(Some(CreateContainerOptions { name: Some(ports.clone()), ..CreateContainerOptions::default() }), server).await?;
        match stop {
            Stop::Before => Ok(()),
            Stop::During => {
                docker.start_container(&ports, None).await?;
                time::sleep(Duration::from_secs(2)).await;
                docker.stop_container(&wanted.name, None).await?;
                Ok(())
            }
            Stop::Never | Stop::Restarts => docker.start_container(&ports, None).await.map_err(Ungated::from),
        }
    };
    let made = async {
        docker.create_network(network(&project)).await?;
        let (gate, listening) = tokio::join!(Box::pin(changed(docker, Change::Create(wanted.clone()))), serving);
        listening?;
        let namespace = format!("container:{}", docker.inspect_container(&wanted.name, None).await?.id.ok_or_else(|| io::Error::other("Docker named no id"))?);
        let probes = HashMap::from([("label".to_owned(), vec![format!("{}={}", Label::Project, Project::Helper)])]);
        let helpers = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(probes), ..ListContainersOptions::default() })).await?;
        let left = helpers.iter().filter(|helper| helper.host_config.as_ref().and_then(|host| host.network_mode.as_deref()) == Some(namespace.as_str())).count();
        Ok::<_, Ungated>((gate, left))
    };
    let gate = made.await;
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    let removed = (docker.remove_container(&ports, forced()).await, docker.remove_container(&wanted.name, forced()).await, docker.remove_network(&network(&project).name).await);
    let (gate, left) = gate?;
    removed.0?;
    removed.1?;
    removed.2?;
    let outcome = gate.map_err(|failures| if failures.len() > NonZero::<usize>::MIN { Ungated::Several(failures) } else { Ungated::Docker(failures.into_nonempty_iter().next().0) });
    match outcome {
        Ok(()) => Ok((Gate::Ready, left)),
        Err(Ungated::Docker(DockerError::Unready { name: _, reason })) => match reason {
            Unready::Failed { command: _, status, said: _ } => Ok((Gate::Failed(status), left)),
            reason @ (Unready::Exited | Unready::Unprobed | Unready::Unforwarded) => Ok((Gate::Unready(reason), left)),
        },
        Err(error) => Err(error),
    }
}

#[rstest]
#[case::tcp_open("ready-tcp-open", r#"{"tcp":80,"within":"10s"}"#, Stop::Never, Gate::Ready)]
#[case::tcp_accepts_and_closes("ready-tcp-closes", r#"{"tcp":9002,"within":"10s"}"#, Stop::Never, Gate::Ready)]
#[case::tcp_resets("ready-tcp-resets", r#"{"tcp":9003,"within":"10s"}"#, Stop::Never, Gate::Ready)]
#[case::tcp_opens_late("ready-tcp-late", r#"{"tcp":9006,"within":"10s"}"#, Stop::Never, Gate::Ready)]
#[case::tcp_within_dockers_old_start_interval("ready-tcp-short", r#"{"tcp":80,"within":"3s"}"#, Stop::Never, Gate::Ready)]
#[case::tcp_holds_nothing("ready-tcp-nothing", r#"{"tcp":9009,"within":"8s"}"#, Stop::Never, Gate::Failed(1))]
#[case::http_answers("ready-http-answers", r#"{"http":":80/health","within":"10s"}"#, Stop::Never, Gate::Ready)]
#[case::http_refused("ready-http-refused", r#"{"http":":9009/health","within":"8s"}"#, Stop::Never, Gate::Failed(7))]
#[case::http_unavailable("ready-http-unavailable", r#"{"http":":9005/health","within":"8s"}"#, Stop::Never, Gate::Failed(22))]
#[case::http_unanswered("ready-http-unanswered", r#"{"http":":9002/health","within":"8s"}"#, Stop::Never, Gate::Failed(56))]
#[case::probed_stopped_first("ready-probed-stopped", r#"{"tcp":80,"within":"10s"}"#, Stop::Before, Gate::Unready(Unready::Exited))]
#[case::probed_restarts("ready-probed-restarts", r#"{"tcp":9010,"within":"20s"}"#, Stop::Restarts, Gate::Ready)]
#[case::probed_exits("ready-probed-exits", r#"{"tcp":9009,"within":"60s"}"#, Stop::During, Gate::Unready(Unready::Exited))]
#[case::exec_healthy("ready-exec-healthy", r#"{"exec":["/whoami","-h"],"within":"10s"}"#, Stop::Never, Gate::Ready)]
#[case::exec_within_dockers_old_start_interval("ready-exec-short", r#"{"exec":["/whoami","-h"],"within":"3s"}"#, Stop::Never, Gate::Ready)]
#[case::exec_unhealthy("ready-exec-unhealthy", r#"{"exec":["/whoami","--refused"],"within":"8s"}"#, Stop::Never, Gate::Failed(2))]
#[case::exec_exited("ready-exec-exited", r#"{"exec":["/whoami","-h"],"within":"60s"}"#, Stop::Before, Gate::Unready(Unready::Exited))]
#[tokio::test]
async fn a_started_container_is_ready_once_its_probe_passes(#[case] case: &str, #[case] stated: &str, #[case] stop: Stop, #[case] gate: Gate) -> Result<(), Box<dyn Error>> {
    let docker = reached(&guested().await?)?;
    stream::iter([WHOAMI, PORTS])
        .then(async |image| {
            docker.create_image(Some(CreateImageOptions { from_image: Some(image.to_owned()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
            Ok::<(), bollard::errors::Error>(())
        })
        .try_collect::<()>()
        .await?;
    assert_eq!(Box::pin(gated(&docker, case, stated, stop)).await?, (gate, 0), "gate of `{{ ready: {stated} }}`, and no helper left in its namespace");
    Ok(())
}
