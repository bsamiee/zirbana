use core::error::Error;
use core::pin::pin;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, HashMap};
use std::io;

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, RestartPolicy, RestartPolicyNameEnum};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, EventsOptions, ListContainersOptions};
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use rstest::rstest;
use tokio::time;
use zirbana_docker::container::{Wanted, wanted};
use zirbana_docker::endpoint::{Docker, observe_daemon};
use zirbana_docker::{DockerError, Unready};
use zirbana_docker::project::{Label, Project, labels, network};
use zirbana_docker::readiness::PIN;
use zirbana_docker::rollout::{Change, changed};
use zirbana_document::definition;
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
    Refused { command: &'static str, argument: &'static str, status: i64 },
    Exited { command: &'static str, status: i64 },
}

#[derive(Debug, Clone, Copy)]
enum Fixture {
    Running,
    Exits,
    StopsOnProbe,
    RestartsOnProbe,
    Listener { after_failure: bool, command: &'static str },
}

async fn gated(docker: &Docker, case: &str, stated: &str, fixture: Fixture, expected: Expected) -> Result<(), Box<dyn Error>> {
    let backend = unique(case);
    let image = match fixture {
        Fixture::StopsOnProbe | Fixture::RestartsOnProbe => SOCAT,
        Fixture::Running | Fixture::Exits | Fixture::Listener { .. } => WHOAMI,
    };
    let document =
        format!(r#"{{"schema":"{}","backend":"{backend}","local":{{"containers":[{{"id":"container:search","image":"{image}","keep":{{"ready":{stated}}}}}]}}}}"#, env!("CARGO_PKG_VERSION"));
    let definition = definition::Project::from_json(document.as_bytes())?;
    let resources = resolved(definition.document(), SYSTEM).map_err(super::diagnostics)?;
    let [container] = <[_; 1]>::try_from(resources.containers).map_err(|containers| io::Error::other(format!("{} containers where one is declared", containers.len())))?;
    let project = Project::Fixture { label: zirbana_session::Label::try_new(&backend)?, home: None, scope: None };
    let pinned = container.image.digest().ok_or_else(|| io::Error::other("the declared image names no digest"))?;
    let declared = wanted(&project, &container, observe_daemon(docker).await?.gateway, &Image::from_reference(&container.image.whole(), pinned).selector(), Timestamp::now(), &[], &BTreeMap::new())?;
    let wanted = match fixture {
        Fixture::Exits => {
            let never = RestartPolicy { name: Some(RestartPolicyNameEnum::NO), maximum_retry_count: None };
            let host_config = HostConfig { restart_policy: Some(never), ..declared.body.host_config.unwrap_or_default() };
            let body = ContainerCreateBody { cmd: Some(vec!["--refused".to_owned()]), host_config: Some(host_config), ..declared.body };
            Wanted { body, ..declared }
        }
        Fixture::StopsOnProbe | Fixture::RestartsOnProbe => {
            let script = "trap 'exit 37' USR1; [ -e /tmp/ran ] && exec nc -lk -p 9010 -e true; touch /tmp/ran; while :; do sleep 0.1; done";
            let entrypoint = Some(["sh", "-c", script].map(str::to_owned).to_vec());
            let policy = match fixture {
                Fixture::RestartsOnProbe => RestartPolicyNameEnum::ON_FAILURE,
                _ => RestartPolicyNameEnum::NO,
            };
            let restart_policy = Some(RestartPolicy { name: Some(policy), maximum_retry_count: None });
            let host_config = Some(HostConfig { restart_policy, ..declared.body.host_config.unwrap_or_default() });
            Wanted { body: ContainerCreateBody { entrypoint, cmd: None, host_config, ..declared.body }, ..declared }
        }
        Fixture::Running | Fixture::Listener { .. } => declared,
    };
    let ports = format!("{backend}-ports");
    let listener = matches!(fixture, Fixture::Listener { .. });
    let names = iter::once(wanted.name.clone()).chain(listener.then(|| ports.clone())).collect();
    let cleanup = Cleanup::named(docker, names, vec![network(&project).name], Vec::new(), Vec::new());
    let change = Change::Create(Box::new(wanted.clone()));
    let network_probe = wanted.gate.as_ref().is_some_and(|gate| matches!(gate.probe, Probe::Tcp(_) | Probe::Http(_)));
    let additional = network_probe.then_some(PIN).into_iter().chain(listener.then_some(SOCAT));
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
    let attempted = async |port: &str| {
        event("start", &wanted.name).await?;
        let id = docker.inspect_container(&wanted.name, None).await?.id.ok_or_else(|| io::Error::other("Docker named no id"))?;
        let namespace = format!("container:{id}");
        let filters = Some(
            [("type".to_owned(), vec!["container".to_owned()]), ("event".to_owned(), vec!["exec_die".to_owned()]), ("label".to_owned(), vec![format!("{}={}", Label::Project, Project::Helper)])]
                .into(),
        );
        let events = docker.events(Some(EventsOptions { since: Some(since.clone()), filters, ..EventsOptions::default() }));
        let own = events.try_filter_map(async |started| {
            let probe = started.actor.and_then(|actor| {
                let fields = actor.attributes?;
                (fields.get("exitCode")?.as_str() == "1").then_some((actor.id?, fields.get("execID")?.clone()))
            });
            let Some((helper, execution)) = probe else { return Ok(None) };
            let current = zirbana_docker::rollout::inspect_container(docker, &helper).await.map_err(io::Error::other).map_err(bollard::errors::Error::from)?;
            let network = current.and_then(|held| held.host_config).and_then(|host| host.network_mode);
            match network.as_deref() {
                Some(held) if held == namespace => {
                    let exec = docker.inspect_exec(&execution).await?;
                    Ok(exec.process_config.filter(|program| {
                        program.arguments.as_ref().is_some_and(|arguments| arguments.last().is_some_and(|argument| argument == port))
                            && (program.entrypoint.as_deref() == Some("nc") || program.arguments.iter().flatten().any(|argument| argument.contains("nc -z")))
                    }))
                }
                _ => Ok(None),
            }
        });
        time::timeout(Duration::from_secs(10), pin!(own).try_next()).await.map_err(io::Error::from)??.ok_or_else(|| io::Error::other("the container never entered its readiness probe"))?;
        Ok::<_, Box<dyn Error>>(id)
    };
    let interrupt = async |id: &str| {
        let command = ["sh", "-c", "kill -USR1 1"].map(str::to_owned);
        docker.output(id, ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }).await.map(drop)
    };
    let serving = async {
        match fixture {
            Fixture::StopsOnProbe => {
                let id = attempted("9009").await?;
                interrupt(&id).await?;
                Ok::<_, Box<dyn Error>>(None)
            }
            Fixture::RestartsOnProbe => {
                let id = attempted("9010").await?;
                let first_start =
                    docker.inspect_container(&id, None).await?.state.and_then(|state| state.started_at).ok_or_else(|| io::Error::other(format!("Docker omitted the first start time of {id}")))?;
                interrupt(&id).await?;
                Ok(Some(first_start))
            }
            Fixture::Running | Fixture::Exits => Ok(None),
            Fixture::Listener { after_failure, command } => {
                match after_failure {
                    true => drop(attempted("9006").await?),
                    false => event("start", &wanted.name).await?,
                }
                let server = ContainerCreateBody {
                    image: Some(SOCAT.to_owned()),
                    entrypoint: Some(["sh", "-c", command].map(str::to_owned).into()),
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
        Expected::Refused { command: program, argument, status: exit } => assert_matches!(
            failed, Some((DockerError::Unready { name, reason: Unready::Failed { command, status, .. } }, []))
                if name == &wanted.name && command.split_whitespace().any(|word| word == program) && command.ends_with(argument) && *status == exit,
            "the {program} probe {stated} refuses by its native exit status",
        ),
        Expected::Exited { command: entry, status: exit } => {
            assert_matches!(
                failed, Some((DockerError::Unready { name, reason: Unready::Failed { command, status, .. } }, []))
                    if name == &wanted.name && command.split_whitespace().next() == Some(entry) && *status == exit,
                "the selected container reports its own native exit before the probe {stated} passed",
            );
            assert_eq!(state.exit_code, Some(exit));
        }
    }
    assert_eq!(state.running, Some(matches!(expected, Expected::Ready)), "Docker state after applying the gate {stated}");
    match fixture {
        Fixture::RestartsOnProbe => {
            let first: Timestamp = first_start.ok_or_else(|| io::Error::other("Docker omitted the original start time"))?.parse()?;
            let second: Timestamp = state.started_at.ok_or_else(|| io::Error::other("Docker omitted the latest start time"))?.parse()?;
            assert!(second > first, "the accepted probe belongs to the restarted run");
        }
        Fixture::Running | Fixture::Exits | Fixture::StopsOnProbe | Fixture::Listener { .. } => (),
    }
    Ok(())
}

#[rstest]
#[case::tcp_opens_late(
    "ready-tcp-late", r#"{"tcp":9006,"within":"10s"}"#,
    Fixture::Listener { after_failure: true, command: "exec socat TCP-LISTEN:9006,fork,reuseaddr,linger=0 EXEC:true" },
    Expected::Ready
)]
#[case::tcp_within_dockers_old_start_interval("ready-tcp-short", r#"{"tcp":80,"within":"3s"}"#, Fixture::Running, Expected::Ready)]
#[case::tcp_holds_nothing("ready-tcp-nothing", r#"{"tcp":9009,"within":"8s"}"#, Fixture::Running, Expected::Refused { command: "nc", argument: "9009", status: 1 })]
#[case::http_answers("ready-http-answers", r#"{"http":":80/health","within":"10s"}"#, Fixture::Running, Expected::Ready)]
#[case::http_refused("ready-http-refused", r#"{"http":":9009/health","within":"8s"}"#, Fixture::Running, Expected::Refused { command: "curl", argument: ":9009/health", status: 7 })]
#[case::http_unavailable(
    "ready-http-unavailable", r#"{"http":":9005/health","within":"8s"}"#,
    Fixture::Listener { after_failure: false, command: r"exec nc -lk -p 9005 -e printf 'HTTP/1.1 503 Service Unavailable\r\nRetry-After: 30\r\nContent-Length: 0\r\nConnection: close\r\n\r\n'" },
    Expected::Refused { command: "curl", argument: ":9005/health", status: 22 }
)]
#[case::probed_stopped_first("ready-probed-stopped", r#"{"tcp":80,"within":"10s"}"#, Fixture::Exits, Expected::Exited { command: "/whoami", status: 2 })]
#[case::probed_restarts("ready-probed-restarts", r#"{"tcp":9010,"within":"20s"}"#, Fixture::RestartsOnProbe, Expected::Ready)]
#[case::probed_exits("ready-probed-exits", r#"{"tcp":9009,"within":"10s"}"#, Fixture::StopsOnProbe, Expected::Exited { command: "sh", status: 37 })]
#[case::exec_healthy("ready-exec-healthy", r#"{"exec":["/whoami","-h"],"within":"3s"}"#, Fixture::Running, Expected::Ready)]
#[case::exec_unhealthy("ready-exec-unhealthy", r#"{"exec":["/whoami","--refused"],"within":"8s"}"#, Fixture::Running, Expected::Refused { command: "/whoami", argument: "--refused", status: 2 })]
#[tokio::test]
async fn a_started_container_is_ready_once_its_probe_passes(#[case] case: &str, #[case] stated: &str, #[case] fixture: Fixture, #[case] expected: Expected) -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    Box::pin(gated(&docker, case, stated, fixture, expected)).await?;
    Ok(())
}
