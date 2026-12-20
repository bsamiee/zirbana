use core::error::Error;
use core::pin::pin;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, HashMap};
use std::io;

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, RestartPolicy, RestartPolicyNameEnum};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, EventsOptions, ListContainersOptions, StopContainerOptions};
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use rstest::rstest;
use tokio::time;
use zirbana_docker::container::{Wanted, wanted};
use zirbana_docker::endpoint::{Docker, observe_daemon};
use zirbana_docker::error::{DockerError, Unready};
use zirbana_docker::project::{Label, Project, labels, network};
use zirbana_docker::readiness::PIN;
use zirbana_docker::rollout::{Change, changed};
use zirbana_document::definition::Document;
use zirbana_document::host::SYSTEM;
use zirbana_document::process::Probe;
use zirbana_image::acquisition::Image;
use zirbana_plan::resources::resolved;

use super::SOCAT;
use crate::support::cleanup::Cleanup;
use crate::support::endpoint::local_docker;
use crate::support::unique;

const WHOAMI: &str = "traefik/whoami@sha256:c4717a8d1f0134a7444e24f881160e033991f23027c6c5a9a3f8fd22e70d1d44";

#[derive(Debug, Clone, Copy)]
enum Expected {
    Ready,
    Refused(&'static str, i64),
    Exited,
}

#[derive(Debug, Clone, Copy)]
enum Stop {
    Never,
    Before,
    During,
    Restarts,
}

async fn gated(docker: &Docker, case: &str, stated: &str, stop: Stop, expected: Expected) -> Result<(), Box<dyn Error>> {
    let backend = unique(case);
    let image = match stop {
        Stop::Restarts => SOCAT,
        _ => WHOAMI,
    };
    let document =
        format!(r#"{{"schema":"{}","backend":"{backend}","local":{{"containers":[{{"id":"container:search","image":"{image}","keep":{{"ready":{stated}}}}}]}}}}"#, env!("CARGO_PKG_VERSION"));
    let document = Document::validated(document.as_bytes())?;
    let resources = resolved(&document, SYSTEM).map_err(super::diagnostics)?;
    let [container] = <[_; 1]>::try_from(resources.containers).map_err(|containers| io::Error::other(format!("{} containers where one is declared", containers.len())))?;
    let project = Project::Fixture { label: backend.parse().map_err(io::Error::other)?, home: None, scope: None };
    let pinned = container.image.digest().ok_or_else(|| io::Error::other("the declared image names no digest"))?;
    let declared = wanted(&project, &container, observe_daemon(docker).await?.gateway, &Image::from_reference(&container.image.whole(), pinned).selector(), Timestamp::now(), &[], &BTreeMap::new())?;
    let wanted = match stop {
        Stop::Before => {
            let never = RestartPolicy { name: Some(RestartPolicyNameEnum::NO), maximum_retry_count: None };
            let host_config = HostConfig { restart_policy: Some(never), ..declared.body.host_config.unwrap_or_default() };
            let body = ContainerCreateBody { cmd: Some(vec!["--refused".to_owned()]), host_config: Some(host_config), ..declared.body };
            Wanted { body, ..declared }
        }
        Stop::Restarts => {
            let script = "[ -e /tmp/ran ] && exec nc -lk -p 9010 -e true; touch /tmp/ran; mkfifo /tmp/finish; read -r line </tmp/finish; exit 1";
            let entrypoint = Some(["sh", "-c", script].map(str::to_owned).to_vec());
            Wanted { body: ContainerCreateBody { entrypoint, cmd: None, ..declared.body }, ..declared }
        }
        Stop::Never | Stop::During => declared,
    };
    let ports = format!("{backend}-ports");
    let cleanup = Cleanup::named(docker, vec![ports.clone(), wanted.name.clone()], vec![network(&project).name], Vec::new(), Vec::new());
    let peer = wanted.gate.as_ref().and_then(|gate| match &gate.probe {
        Probe::Tcp(port) if port.get() == 9003 => Some((false, "exec socat TCP-LISTEN:9003,fork,reuseaddr,linger=0 EXEC:true")),
        Probe::Tcp(port) if port.get() == 9006 => Some((true, "exec nc -lk -p 9006 -e true")),
        Probe::Http(http) if http.port.get() == 9005 =>
            Some((false, r"exec nc -lk -p 9005 -e printf 'HTTP/1.1 503 Service Unavailable\r\nRetry-After: 30\r\nContent-Length: 0\r\nConnection: close\r\n\r\n'")),
        Probe::Exec(_) | Probe::Tcp(_) | Probe::Http(_) => None,
    });
    let change = Change::Create(Box::new(wanted.clone()));
    let additional = change.needs_helper().then_some(PIN).into_iter().chain((peer.is_some() && image != SOCAT).then_some(SOCAT));
    stream::iter(iter::once(image).chain(additional))
        .map(async |image| docker.create_image(Some(CreateImageOptions { from_image: Some(image.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await)
        .buffer_unordered(3)
        .try_collect::<Vec<_>>()
        .await?;
    let since = docker.info().await?.system_time.ok_or_else(|| io::Error::other("Docker reported no system time"))?;
    let since = since.parse::<Timestamp>().map_err(io::Error::other)?.as_second().to_string();
    let event = async |action: &str, selected: &str| {
        let filters = Some([("type".to_owned(), vec!["container".to_owned()]), ("event".to_owned(), vec![action.to_owned()]), ("container".to_owned(), vec![selected.to_owned()])].into());
        let mut events = docker.events(Some(EventsOptions { since: Some(since.clone()), filters, ..EventsOptions::default() }));
        time::timeout(Duration::from_secs(30), events.try_next()).await.map_err(io::Error::from)??.ok_or_else(|| io::Error::other(format!("Docker never returned {action} for {selected}")))?;
        Ok::<_, Box<dyn Error>>(())
    };
    let attempted = async {
        event("start", &wanted.name).await?;
        let id = docker.inspect_container(&wanted.name, None).await?.id.ok_or_else(|| io::Error::other("Docker named no id"))?;
        let namespace = format!("container:{id}");
        let filters = Some(
            [("type".to_owned(), vec!["container".to_owned()]), ("event".to_owned(), vec!["exec_die".to_owned()]), ("label".to_owned(), vec![format!("{}={}", Label::Project, Project::Helper)])]
                .into(),
        );
        let events = docker.events(Some(EventsOptions { since: Some(since.clone()), filters, ..EventsOptions::default() }));
        let own = events.try_filter_map(async |started| {
            let Some(helper) = started.actor.and_then(|actor| {
                let failure = actor.attributes.as_ref()?.get("exitCode")? != "0";
                actor.id.filter(|_| failure)
            }) else {
                return Ok(None);
            };
            let current = zirbana_docker::rollout::inspect_container(docker, &helper).await.map_err(io::Error::other).map_err(bollard::errors::Error::from)?;
            Ok(current.and_then(|held| held.host_config).and_then(|host| host.network_mode).filter(|network| network == &namespace))
        });
        time::timeout(Duration::from_secs(10), pin!(own).try_next()).await.map_err(io::Error::from)??.ok_or_else(|| io::Error::other("the container never entered its readiness probe"))?;
        Ok::<_, Box<dyn Error>>(id)
    };
    let serving = async {
        match (stop, peer) {
            (Stop::During, _) => {
                let id = attempted.await?;
                docker.stop_container(&id, Some(StopContainerOptions { t: Some(1), ..StopContainerOptions::default() })).await?;
                Ok::<_, Box<dyn Error>>(None)
            }
            (Stop::Restarts, _) => {
                let id = attempted.await?;
                let first_start =
                    docker.inspect_container(&id, None).await?.state.and_then(|state| state.started_at).ok_or_else(|| io::Error::other(format!("Docker omitted the first start time of {id}")))?;
                let command = ["sh", "-c", "printf 'restart\n' >/tmp/finish"].map(str::to_owned);
                docker.output(&id, ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }).await?;
                Ok(Some(first_start))
            }
            (Stop::Before, _) | (Stop::Never, None) => Ok(None),
            (Stop::Never, Some((after_failure, script))) => {
                match after_failure {
                    true => drop(attempted.await?),
                    false => event("start", &wanted.name).await?,
                }
                let server = ContainerCreateBody {
                    image: Some(SOCAT.to_owned()),
                    entrypoint: Some(["sh", "-c", script].map(str::to_owned).into()),
                    labels: Some(labels(&project)),
                    host_config: Some(HostConfig { network_mode: Some(format!("container:{}", wanted.name)), ..HostConfig::default() }),
                    ..ContainerCreateBody::default()
                };
                docker.create_container(Some(CreateContainerOptions { name: Some(ports.clone()), ..CreateContainerOptions::default() }), server).await?;
                docker.start_container(&ports, None).await?;
                Ok(None)
            }
        }
    };
    let made = async {
        docker.create_network(network(&project)).await?;
        let (gate, listening) = tokio::join!(Box::pin(changed(docker, change)), serving);
        let first_start = listening?;
        let observed = docker.inspect_container(&wanted.name, None).await?;
        let namespace = format!("container:{}", observed.id.ok_or_else(|| io::Error::other("Docker named no id"))?);
        let probes = HashMap::from([("label".to_owned(), vec![format!("{}={}", Label::Project, Project::Helper)])]);
        let helpers = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(probes), ..ListContainersOptions::default() })).await?;
        let left = helpers
            .into_iter()
            .filter(|helper| helper.host_config.as_ref().and_then(|host| host.network_mode.as_deref()) == Some(namespace.as_str()))
            .filter_map(|helper| helper.id)
            .collect::<Vec<_>>();
        Ok::<_, Box<dyn Error>>((gate, observed.state, first_start, left))
    };
    let gate = made.await;
    let cleaned = cleanup.closed().await;
    let (gate, state, first_start, left) = gate?;
    cleaned?;
    let state = state.ok_or_else(|| io::Error::other(format!("Docker omitted the runtime state of {}", wanted.name)))?;
    assert_eq!(left, Vec::<String>::new(), "probe helpers still attached to {}", wanted.name);
    let failed = gate.as_ref().err().map(|failures| failures.split_first());
    match expected {
        Expected::Ready => assert_matches!(gate, Ok(()), "readiness of {stated}"),
        Expected::Refused(tool, exit) => assert_matches!(
            failed, Some((DockerError::Unready { name, reason: Unready::Failed { command, status, .. } }, []))
                if name == &wanted.name && command.split_whitespace().next() == Some(tool) && *status == exit,
            "the {tool} probe {stated} refuses by its native exit status",
        ),
        Expected::Exited => assert_matches!(
            failed, Some((DockerError::Unready { name, reason: Unready::Exited }, [])) if name == &wanted.name,
            "the selected container exited before the probe {stated} passed",
        ),
    }
    assert_eq!(state.running, Some(matches!(expected, Expected::Ready)), "Docker state after applying the gate {stated}");
    match first_start {
        Some(first) => assert_matches!(state.started_at, Some(second) if second != first, "the accepted probe belongs to the restarted run"),
        None => (),
    }
    Ok(())
}

#[rstest]
#[case::tcp_resets("ready-tcp-resets", r#"{"tcp":9003,"within":"10s"}"#, Stop::Never, Expected::Ready)]
#[case::tcp_opens_late("ready-tcp-late", r#"{"tcp":9006,"within":"10s"}"#, Stop::Never, Expected::Ready)]
#[case::tcp_within_dockers_old_start_interval("ready-tcp-short", r#"{"tcp":80,"within":"3s"}"#, Stop::Never, Expected::Ready)]
#[case::tcp_holds_nothing("ready-tcp-nothing", r#"{"tcp":9009,"within":"8s"}"#, Stop::Never, Expected::Refused("nc", 1))]
#[case::http_answers("ready-http-answers", r#"{"http":":80/health","within":"10s"}"#, Stop::Never, Expected::Ready)]
#[case::http_refused("ready-http-refused", r#"{"http":":9009/health","within":"8s"}"#, Stop::Never, Expected::Refused("curl", 7))]
#[case::http_unavailable("ready-http-unavailable", r#"{"http":":9005/health","within":"8s"}"#, Stop::Never, Expected::Refused("curl", 22))]
#[case::probed_stopped_first("ready-probed-stopped", r#"{"tcp":80,"within":"10s"}"#, Stop::Before, Expected::Exited)]
#[case::probed_restarts("ready-probed-restarts", r#"{"tcp":9010,"within":"20s"}"#, Stop::Restarts, Expected::Ready)]
#[case::probed_exits("ready-probed-exits", r#"{"tcp":9009,"within":"60s"}"#, Stop::During, Expected::Exited)]
#[case::exec_healthy("ready-exec-healthy", r#"{"exec":["/whoami","-h"],"within":"3s"}"#, Stop::Never, Expected::Ready)]
#[case::exec_unhealthy("ready-exec-unhealthy", r#"{"exec":["/whoami","--refused"],"within":"8s"}"#, Stop::Never, Expected::Refused("/whoami", 2))]
#[case::exec_exited("ready-exec-exited", r#"{"exec":["/whoami","-h"],"within":"60s"}"#, Stop::Before, Expected::Exited)]
#[tokio::test]
async fn a_started_container_is_ready_once_its_probe_passes(#[case] case: &str, #[case] stated: &str, #[case] stop: Stop, #[case] expected: Expected) -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    Box::pin(gated(&docker, case, stated, stop, expected)).await?;
    Ok(())
}
