use core::{net::SocketAddr, num::NonZero, time::Duration};
use std::collections::BTreeMap;
use std::path::Path;

use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum, ContainerSummaryStateEnum};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::{Client, redirect::Policy};
use serde::{Deserialize, Serialize};
use tokio::time::{MissedTickBehavior, interval};
use zirbana::app::process::{Http, Lifecycle};
use zirbana::daemon::{CommandLine, Daemon, LIVENESS, Supervision};
use zirbana::reference::{Id, Kind};
use zirbana::route::Addressed;
use zirbana_docker::containers::{is_running, labels, name_of, names};
use zirbana_docker::networks;
use zirbana_docker::{ContainerSpec, Docker, Host, Project};
use zirbana_placement::placement::Placement;
use zirbana_service_manager::supervision::{Restart, Scope, Start, Stop};

use super::served;
use crate::host::{
    Run,
    paths::{EngineHome, Location},
};
use crate::ownership::{NAMESPACE, WorkloadLabel, ingress_project, labelled};
use crate::worker::{Duty, VARIABLE};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const INTERVAL: Duration = Duration::from_secs(5);
pub(super) const TIMEOUT: Duration = Duration::from_secs(2);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct Probe {
    port: NonZero<u16>,
    path: Option<String>,
    grace: Duration,
    #[serde(default)]
    routes: Vec<Target>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub(crate) struct Target {
    hostname: String,
    path: String,
}

struct Response {
    id: String,
    started: String,
    name: String,
    timeouts: BTreeMap<usize, u8>,
}

impl Probe {
    pub(super) fn recorded(held: &ContainerInspectResponse) -> Result<Option<Self>, DeploymentError> {
        Ok(labelled(labels(held), WorkloadLabel::Liveness).map(|recorded| zirbana::decoding::read(recorded.as_bytes())).transpose()?)
    }

    pub(super) fn on(&self, port: NonZero<u16>) -> Option<&str> { self.path.as_deref().filter(|_| self.port == port) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn mark<'route>(spec: &mut ContainerSpec, port: NonZero<u16>, keep: &Lifecycle<NonZero<u16>>, routes: impl Iterator<Item = &'route Addressed>) -> Result<(), DeploymentError> {
    let path = path(keep, Some(port));
    let routes = targets(routes, path);
    let probe = Probe { port, path: path.map(str::to_owned), grace: spec.probe.within, routes };
    if !probe.routes.is_empty() {
        drop(spec.body.labels.get_or_insert_default().insert(NAMESPACE.key(WorkloadLabel::Liveness), serde_json::to_string(&probe)?));
    }
    Ok(())
}

pub(crate) fn path(keep: &Lifecycle<NonZero<u16>>, port: Option<NonZero<u16>>) -> Option<&str> {
    match &keep.ready.as_ref()?.probe {
        zirbana::app::process::Probe::Http(Http { port: probe, path }) if port == Some(*probe) => Some(path.as_str()),
        _ => None,
    }
}

pub(crate) fn targets<'route>(routes: impl Iterator<Item = &'route Addressed>, path: Option<&str>) -> Vec<Target> {
    routes.map(|route| Target { hostname: route.address.fqdn.to_string(), path: path.unwrap_or_else(|| fallback(route)).to_owned() }).sorted().dedup().collect()
}

pub(super) fn fallback(route: &Addressed) -> &str { route.route.path.as_ref().map_or("/", AsRef::as_ref) }

pub(super) const fn accepts(status: u16, fallback: bool) -> bool { matches!(status, 200..=399) || fallback && matches!(status, 400..=499) && !matches!(status, 408 | 429) }

pub(crate) fn required(placement: &Placement, machine: &Id<{ Kind::Machine }>) -> bool {
    placement.ingress.as_ref() == Some(machine) && !placement.routes.is_empty()
        || placement.resources.volumes.iter().any(|volume| volume.disk.is_some() && volume.on == *machine)
        || placement.routes.iter().filter_map(|route| served(placement, route.route.target.declared()?)).any(|(machines, _)| machines.contains(&machine))
}

pub(crate) fn daemon(project: &Project, version: &str) -> Result<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, DeploymentError> {
    let program = EngineHome::System.path(Location::Engine { version }).display().to_string().parse()?;
    let duty = serde_json::to_string(&Duty::Liveness(project.name.clone()))?;
    Ok(Daemon {
        id: Id::parse_name(LIVENESS)?,
        command: CommandLine { program, arguments: Duty::command() },
        scope: Scope::System,
        env: [(VARIABLE.parse().map_err(zirbana_placement::PlanError::from)?, duty.into())].into(),
        keep: Supervision { start: Start::Boot, restart: Restart::Always, stop: Stop::default(), .. },
        on: (),
        ..
    })
}

pub(crate) async fn watch(run: &Run, project_name: String) -> Result<(), DeploymentError> {
    let project = Project::new(NAMESPACE, project_name);
    let docker = Docker::connect(Host::socket(Path::new(zirbana_docker::client::hosts::SYSTEM_SOCKET)))?;
    let http = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .pool_max_idle_per_host(0)
        .connect_timeout(TIMEOUT / 2)
        .timeout(TIMEOUT)
        .build()
        .map_err(|error| DeploymentError::foreign(FailureClass::Unavailable, error))?;
    let mut timer = interval(INTERVAL);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    run.held(async || {
        let monitoring = stream::unfold((timer, BTreeMap::new()), async |(mut ticks, previous)| {
            ticks.tick().await;
            let history = match inspect(&docker, &project, &http, &previous).await {
                Ok(seen) => {
                    let advancing = stream::iter(seen).map(async |Response { id, started, name, timeouts }| {
                        let still_hung = timeouts.values().any(|&count| count >= 3)
                            && docker
                                .container(&name)
                                .await
                                .ok()
                                .flatten()
                                .is_some_and(|held| held.id.as_ref() == Some(&id) && is_running(&held) && held.state.as_ref().and_then(|state| state.started_at.as_ref()) == Some(&started));
                        let restarted = OptionFuture::from(still_hung.then(|| docker.restart(&id))).await;
                        restarted.as_ref().into_iter().for_each(|result| match result {
                            Ok(()) => tracing::warn!(container = name, "restarted after repeated liveness failures"),
                            Err(error) => tracing::warn!(container = name, %error, "could not restart an unresponsive container"),
                        });
                        (!timeouts.is_empty() && !matches!(restarted, Some(Ok(())))).then_some((id, (started, timeouts)))
                    });
                    advancing.buffer_unordered(crate::host::processors().get()).filter_map(core::future::ready).collect().await
                }
                Err(error) => {
                    tracing::warn!(%error, "could not observe routed containers");
                    BTreeMap::new()
                }
            };
            Some(((), (ticks, history)))
        });
        monitoring.for_each(async |()| ()).await;
        Ok(())
    })
    .await
}

async fn inspect(docker: &Docker, project: &Project, http: &Client, history: &BTreeMap<String, (String, BTreeMap<usize, u8>)>) -> Result<Vec<Response>, DeploymentError> {
    let network = project.network().name;
    let frontend = ingress_project(project);
    let shared = (frontend.name != project.name).then_some(frontend.as_ref());
    let listed = core::iter::once(project).chain(shared).map(async |owner| {
        let listed = docker.project_containers(owner).await?;
        Ok::<_, DeploymentError>(listed.into_iter().filter(|held| owner.runs_currently(held)).collect::<Vec<_>>())
    });
    let listed = join_all(listed).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    let current = listed
        .iter()
        .flatten()
        .filter(|held| labelled(held.labels.as_ref(), WorkloadLabel::Liveness).is_some() || matches!(held.state, Some(ContainerSummaryStateEnum::CREATED | ContainerSummaryStateEnum::EXITED)));
    let probes = stream::iter(current.filter_map(|held| Some((held.id.as_deref()?, names(held).next()?)))).map(async |(id, name)| {
        let observed = async {
            let container = docker.container(name).await?.filter(|held| held.id.as_deref() == Some(id) && name_of(held) == Some(name));
            let known = container.as_ref().and_then(|inspected| Some((inspected, inspected.state.as_ref()?)));
            let settled = async |(held, state): (&ContainerInspectResponse, &bollard::models::ContainerState)| {
                if matches!(state.status, Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::EXITED | ContainerStateStatusEnum::STOPPED))
                    && (crate::storage::filesystems::retry(held, state)
                        || state.error.as_ref().is_some_and(|said| said.contains("failed to set up container networking"))
                            && [WorkloadLabel::Liveness, WorkloadLabel::Ingress].into_iter().any(|label| labelled(labels(held), label).is_some()))
                {
                    docker.launch(id).await?;
                }
                let configured = Probe::recorded(held)?;
                let live = state.started_at.as_deref().filter(|_| is_running(held));
                let startup = live.and_then(|started| started.parse::<Timestamp>().ok().map(|time| (started, time)));
                let target = configured.zip(startup).zip(networks::addresses(held, &network).next());
                match target {
                    Some(((probe, (started, since)), ip)) => {
                        let warmed = Duration::try_from(Timestamp::now().duration_since(since)).is_ok_and(|elapsed| elapsed >= probe.grace);
                        if !warmed {
                            return Ok(None);
                        }
                        let socket = SocketAddr::new(ip, probe.port.get());
                        let previous = history.get(id).filter(|(sampled, _)| sampled == started).map(|(_, counts)| counts);
                        let probing = probe.routes.iter().enumerate().map(async |(index, Target { hostname, path })| {
                            let request = http.get(format!("http://{socket}{path}")).header(http::header::HOST, hostname.as_str());
                            match request.send().await {
                                Err(error) if error.is_timeout() && !error.is_connect() => {
                                    let count = previous.and_then(|counts| counts.get(&index)).copied().unwrap_or_default();
                                    Some((index, count.saturating_add(1)))
                                }
                                Ok(response) if !accepts(response.status().as_u16(), probe.path.is_none()) => {
                                    tracing::debug!(container = id, %hostname, %path, status = %response.status(), "routed backend returned an unsuccessful liveness response");
                                    None
                                }
                                Ok(_) | Err(_) => None,
                            }
                        });
                        let timeouts = join_all(probing).await.into_iter().flatten().collect::<BTreeMap<_, _>>();
                        Ok::<_, DeploymentError>((!timeouts.is_empty()).then(|| Response { id: id.to_owned(), started: started.to_owned(), name: name.to_owned(), timeouts }))
                    }
                    None => Ok(None),
                }
            };
            OptionFuture::from(known.map(settled)).await.transpose().map(Option::flatten)
        };
        observed.await.unwrap_or_else(|error| {
            tracing::warn!(container = id, %error, "could not observe container liveness");
            None
        })
    });
    Ok(probes.buffer_unordered(crate::host::processors().get()).filter_map(core::future::ready).collect().await)
}
