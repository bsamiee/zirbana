use core::net::{IpAddr, SocketAddr};
use core::{num::NonZero, pin::pin, time::Duration};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use bollard::container::StartContainerResult;
use bollard::errors::Error;
use bollard::models::{ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, ContainerSummary, ContainerUpdateBody, RestartPolicyNameEnum};
use bollard::query_parameters::{KillContainerOptions, ListContainersOptions, RemoveContainerOptions, RenameContainerOptions, WaitContainerOptions};
use futures::{TryStreamExt, future};
use itertools::Itertools;
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use tokio::time::{sleep, timeout};

use crate::client::{Docker, ProjectClient, run_bounded};
use crate::errors::{DockerError, allow_missing, decode};
use crate::ownership::{Label, Namespace};
use crate::ports::{self, ContainerPort, PublishedPort};

// --- [MODULES] -------------------------------------------------------------------------

pub mod commands;
pub mod comparison;
pub mod connections;
pub mod events;
pub mod files;
pub mod health;
pub mod liveness;
pub mod logs;
pub mod pause;
mod revision;
pub mod runs;
pub(crate) mod specification;
pub mod succession;
pub mod supervision;
pub mod temporary;

// --- [VALUES] --------------------------------------------------------------------------

const ANONYMOUS_VOLUME_LABEL: &str = "com.docker.volume.anonymous";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub state: State,
    pub restarts: u64,
    pub started: Option<Timestamp>,
    pub finished: Option<Timestamp>,
    pub inspection: ContainerInspectResponse,
}

impl Container {
    pub fn labels(&self) -> Option<&HashMap<String, String>> { self.inspection.config.as_ref()?.labels.as_ref() }
    pub fn removes_itself(&self) -> bool { self.inspection.host_config.as_ref().is_some_and(|host| host.auto_remove == Some(true)) }

    pub fn volumes(&self) -> impl Iterator<Item = &str> {
        self.inspection.mounts.iter().flatten().filter(|mount| mount.typ.as_deref() == Some("volume")).filter_map(|mount| mount.name.as_deref()).unique()
    }

    pub(crate) fn recorded<T: DeserializeOwned>(&self, namespace: &Namespace, label: Label) -> Result<Option<T>, DockerError> {
        let subject = || format!("label `{}` of container {}", namespace.key(label), self.name);
        namespace.value(self.labels(), label).map(|recorded| decode(&subject(), recorded.as_bytes())).transpose()
    }

    // --- [LIFECYCLE]

    pub fn stop_timeout(&self) -> Option<Duration> { u64::try_from(self.inspection.config.as_ref()?.stop_timeout?).ok().map(Duration::from_secs) }
    pub const fn is_running(&self) -> bool { matches!(self.state, State::Running) }
    pub const fn is_active(&self) -> bool { matches!(self.state, State::Running | State::Paused | State::Restarting(_)) }
    pub fn is_completed(&self) -> bool { self.has_ended() && self.exit().is_some_and(Exit::is_success) }
    pub const fn has_restarted(&self) -> bool { self.restarts > 0 || self.finished.is_some() }

    pub const fn exit(&self) -> Option<&Exit> {
        match &self.state {
            State::Restarting(exit) | State::Exited(exit) | State::Removing(exit) | State::Dead(exit) => Some(exit),
            State::Created | State::Refused(_) | State::Running | State::Paused => None,
        }
    }

    pub fn has_ended(&self) -> bool {
        let State::Exited(exit) = &self.state else { return false };
        match self.restart_policy() {
            None | Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY) => true,
            Some(RestartPolicyNameEnum::ON_FAILURE) => exit.is_success(),
            Some(RestartPolicyNameEnum::ALWAYS | RestartPolicyNameEnum::UNLESS_STOPPED) => false,
        }
    }

    pub fn start_failure(&self) -> Option<StartFailure> {
        let reason = self.inspection.state.as_ref()?.error.as_deref()?;
        let volume = reason.split_once("failed to mount local volume: mount ").and_then(|(_, mount)| mount.split_once(':'));
        let network = reason.contains("failed to set up container networking").then_some(StartFailure::Network);
        volume.map(|(device, _)| StartFailure::Volume { device: device.into() }).or(network)
    }

    pub(crate) fn restart_policy(&self) -> Option<RestartPolicyNameEnum> { self.inspection.host_config.as_ref()?.restart_policy.as_ref()?.name }

    // --- [PORTS]

    pub fn served(&self) -> impl Iterator<Item = PublishedPort> { ports::served(self.inspection.network_settings.as_ref().and_then(|settings| settings.ports.as_ref())) }
    pub fn occupied(&self) -> impl Iterator<Item = PublishedPort> { ports::requested(self.inspection.host_config.as_ref()).chain(self.served()) }

    pub fn endpoint(&self, port: NonZero<u16>, accepts: impl Fn(&IpAddr) -> bool) -> Option<SocketAddr> {
        self.served().filter(|published| published.container == ContainerPort::tcp(port)).filter_map(|published| published.socket()).find(|socket| accepts(&socket.ip()))
    }

    pub(crate) fn drawn_ports(&self, namespace: &Namespace) -> impl Iterator<Item = NonZero<u16>> {
        namespace.value(self.labels(), Label::DrawnPorts).into_iter().flat_map(|drawn| drawn.split(',')).filter_map(|port| port.parse().ok())
    }
}

impl TryFrom<ContainerInspectResponse> for Container {
    type Error = DockerError;

    fn try_from(inspection: ContainerInspectResponse) -> Result<Self, DockerError> {
        let name = inspection.name.as_deref().unwrap_or_default().trim_start_matches('/').to_owned();
        let missing = |fact: &str| DockerError::missing(format!("{fact} of container {name}"));
        let id = inspection.id.clone().ok_or_else(|| missing("ID"))?;
        let recorded = inspection.state.as_ref().ok_or_else(|| missing("state"))?;
        let state = State::read(recorded).ok_or_else(|| missing("status"))?;
        let [started, finished] = [&recorded.started_at, &recorded.finished_at].try_map(|at| instant(&format!("container {name}"), at.as_deref()))?;
        let restarts = inspection.restart_count.and_then(|count| u64::try_from(count).ok()).unwrap_or_default();
        Ok(Self { id, name, state, restarts, started, finished, inspection })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Created,
    Refused(String),
    Running,
    Paused,
    Restarting(Exit),
    Exited(Exit),
    Removing(Exit),
    Dead(Exit),
}

impl State {
    fn read(state: &ContainerState) -> Option<Self> {
        let refusal = state.error.as_ref().filter(|reason| !reason.is_empty());
        match state.status? {
            ContainerStateStatusEnum::CREATED => Some(refusal.map_or(Self::Created, |reason| Self::Refused(reason.clone()))),
            ContainerStateStatusEnum::RUNNING | ContainerStateStatusEnum::STOPPING => Some(Self::Running),
            ContainerStateStatusEnum::PAUSED => Some(Self::Paused),
            ContainerStateStatusEnum::RESTARTING => Some(Self::Restarting(recorded_exit(state))),
            ContainerStateStatusEnum::EXITED | ContainerStateStatusEnum::STOPPED => Some(Self::Exited(recorded_exit(state))),
            ContainerStateStatusEnum::REMOVING => Some(Self::Removing(recorded_exit(state))),
            ContainerStateStatusEnum::DEAD => Some(Self::Dead(recorded_exit(state))),
            ContainerStateStatusEnum::EMPTY => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartFailure {
    Network,
    Volume { device: PathBuf },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Docker {
    pub async fn containers(&self, filters: HashMap<String, Vec<String>>) -> Result<Vec<ContainerSummary>, DockerError> {
        Ok(self.api().list_containers(Some(ListContainersOptions { all: true, filters: Some(filters), ..ListContainersOptions::default() })).await?)
    }

    pub async fn running_containers(&self) -> Result<Vec<ContainerSummary>, DockerError> { Ok(self.api().list_containers(None::<ListContainersOptions>).await?) }
    pub async fn container(&self, name: &str) -> Result<Option<Container>, DockerError> { allow_missing(self.api().inspect_container(name, None).await)?.map(Container::try_from).transpose() }

    pub async fn occupied_ports(&self) -> Result<BTreeSet<NonZero<u16>>, DockerError> {
        const REQUESTS: NonZero<usize> = NonZero::new(8).unwrap();
        let listed = self.containers(HashMap::new()).await?;
        let inspecting = listed.iter().map(async |summary| self.container(summary_id(summary)?).await);
        Ok(published_ports(&run_bounded(inspecting.collect(), REQUESTS).await?.into_iter().flatten().collect::<Vec<_>>()))
    }
}

pub fn names(summary: &ContainerSummary) -> impl Iterator<Item = &str> { summary.names.iter().flatten().map(|name| name.trim_start_matches('/')) }
pub fn published_ports(containers: &[Container]) -> BTreeSet<NonZero<u16>> { containers.iter().flat_map(Container::occupied).filter_map(|published| published.port).collect() }

pub(crate) fn summary_id(summary: &ContainerSummary) -> Result<&str, DockerError> {
    summary.id.as_deref().ok_or_else(|| DockerError::missing(format!("ID of container {}", names(summary).format(", "))))
}

pub(crate) fn instant(subject: &str, text: Option<&str>) -> Result<Option<Timestamp>, DockerError> {
    let at = text.filter(|text| !text.is_empty()).map(str::parse::<Timestamp>).transpose().map_err(|source| DockerError::malformed(format!("time of {subject}"), source))?;
    Ok(at.filter(|at| *at > Timestamp::UNIX_EPOCH))
}

pub(crate) fn recorded_exit(state: &ContainerState) -> Exit {
    let killed = (state.oom_killed == Some(true)).then_some(ExitCause::OutOfMemory);
    exit(state.exit_code.unwrap_or_default(), killed.or_else(|| state.error.clone().filter(|reason| !reason.is_empty()).map(ExitCause::Runtime)))
}

fn exit_code(status: i64) -> u32 { u32::try_from(status).unwrap_or(u32::MAX) }
fn exit(status: i64, cause: Option<ExitCause>) -> Exit { Exit { status: exit_code(status), cause: cause.filter(|_| status != 0) } }

// --- [CHANGES]

impl Docker {
    pub async fn rename(&self, id: &str, name: &str) -> Result<(), DockerError> {
        let renamed = self.api().rename_container(id, RenameContainerOptions { name: name.to_owned() }).await;
        self.recover_request("rename container", id, renamed, |container| (container.name == name).then_some(())).await
    }

    pub async fn update(&self, container: &str, change: ContainerUpdateBody) -> Result<(), DockerError> {
        self.api().update_container(container, change).await.map_err(DockerError::operation("update", container))
    }

    pub async fn launch(&self, container: &str) -> Result<StartContainerResult, DockerError> {
        let started = self.api().start_container(container, None).await;
        self.recover_request("start container", container, started, |container| container.is_running().then_some(StartContainerResult::Started)).await
    }

    pub async fn restart(&self, container: &str) -> Result<(), DockerError> { self.api().restart_container(container, None).await.map_err(DockerError::operation("restart", container)) }
    pub async fn stop(&self, container: &str) -> Result<(), DockerError> { allow_missing(self.api().stop_container(container, None).await).map(drop) }

    pub async fn kill(&self, container: &str) -> Result<(), DockerError> {
        match self.api().kill_container(container, None).await {
            Err(Error::DockerResponseServerError { status_code: 404 | 409, .. }) => Ok(()),
            killed => Ok(killed?),
        }
    }

    pub async fn terminate(&self, container: &str, within: Duration, is_idle: impl AsyncFn() -> bool) -> Result<(), DockerError> {
        const PAUSE: Duration = Duration::from_secs(1);
        match self.api().kill_container(container, Some(KillContainerOptions { signal: Signal::Term.to_string() })).await {
            Err(Error::DockerResponseServerError { status_code: 404 | 409, .. }) => return Ok(()),
            asked => asked?,
        }
        let ending = async {
            loop {
                sleep(PAUSE).await;
                if !self.container(container).await?.is_some_and(|current| current.is_active()) || is_idle().await {
                    break Ok::<_, DockerError>(());
                }
            }
        };
        timeout(within, ending).await.unwrap_or(Ok(()))?;
        self.kill(container).await
    }

    async fn recover_request<T>(&self, operation: &'static str, container: &str, answer: Result<T, Error>, recovered: impl FnOnce(&Container) -> Option<T>) -> Result<T, DockerError> {
        let refused = match answer {
            Ok(done) => return Ok(done),
            Err(refused) => refused,
        };
        let current = self.container(container).await.ok().flatten();
        let subject = current.as_ref().map_or(container, |current| &current.name);
        current.as_ref().and_then(recovered).ok_or_else(|| DockerError::operation(operation, subject)(refused))
    }
}

// --- [REMOVAL]

impl Docker {
    pub async fn stop_and_remove(&self, container: &str) -> Result<(), DockerError> {
        let Some(current) = self.container(container).await? else { return Ok(()) };
        let docker = self.clone();
        self.finishing(Box::pin(async move { docker.remove_after(&current, docker.stop(&current.id)).await })).await
    }

    pub async fn remove_stopped(&self, id: &str) -> Result<(), DockerError> {
        let options = RemoveContainerOptions { v: true, ..RemoveContainerOptions::default() };
        allow_missing(self.api().remove_container(id, Some(options)).await).map(drop)
    }

    pub async fn remove(&self, container: &str) -> Result<(), DockerError> {
        let options = RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() };
        match self.api().remove_container(container, Some(options)).await {
            Err(Error::DockerResponseServerError { status_code: 409, message }) if message.ends_with(" is already in progress") => self.wait_removed(container).await,
            removal => allow_missing(removal).map(drop),
        }
    }

    pub async fn wait_removed(&self, container: &str) -> Result<(), DockerError> {
        match self.woken(container, "removed").await {
            Err(gone) if gone.status() == Some(404) => return Ok(()),
            woken => woken?,
        }
        match self.container(container).await? {
            Some(Container { name, state: State::Dead(exit), .. }) => {
                let failed = Error::DockerContainerWaitError { error: "another removal of it failed".to_owned(), code: exit.status.into() };
                Err(DockerError::operation("remove container", name)(failed))
            }
            Some(_) | None => Ok(()),
        }
    }

    async fn woken(&self, container: &str, condition: &str) -> Result<(), DockerError> {
        let options = WaitContainerOptions { condition: condition.to_owned() };
        match pin!(self.api().wait_container(container, Some(options))).try_next().await {
            Ok(Some(_)) | Err(Error::DockerContainerWaitError { .. }) => Ok(()),
            Ok(None) => Err(DockerError::missing(container)),
            Err(source) => Err(source.into()),
        }
    }

    pub(crate) async fn remove_unless_running(&self, id: &str) -> Result<(), DockerError> {
        match self.remove_stopped(id).await {
            Err(running) if running.status() == Some(409) => Ok(()),
            removed => removed,
        }
    }

    async fn remove_after(&self, container: &Container, stopping: impl Future<Output = Result<(), DockerError>>) -> Result<(), DockerError> {
        let volumes = future::join_all(container.volumes().map(|name| self.volume(name))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        stopping.await?;
        let (docker, id) = (self.clone(), container.id.clone());
        let removing = async move {
            docker.remove(&id).await?;
            let anonymous = volumes.iter().flatten().filter(|volume| volume.labels.contains_key(ANONYMOUS_VOLUME_LABEL));
            let removing = anonymous.map(async |volume| match docker.remove_observed_volume(volume).await {
                Err(in_use) if in_use.status() == Some(409) => Ok(()),
                removed => removed,
            });
            future::join_all(removing).await.into_iter().collect::<Result<(), DockerError>>()
        };
        self.finishing(Box::pin(removing)).await
    }
}

impl ProjectClient {
    pub async fn drain_and_remove(&self, container: &str) -> Result<(), DockerError> {
        let Some(current) = self.container(container).await? else { return Ok(()) };
        self.remove_after(&current, Box::pin(self.drain_and_stop(&current.id, Duration::MAX))).await
    }

    pub(crate) async fn retire(&self, container: &str) -> Result<(), DockerError> {
        let Some(former) = self.container(container).await? else { return Ok(()) };
        self.drain_and_remove(&former.id).await?;
        let looking = former.volumes().map(async |name| Ok((self.volume(name).await?.is_some() && self.volume_consumers(name).await?.is_empty()).then_some(name)));
        let left = DockerError::gather(future::join_all(looking).await)?.into_iter().flatten().join(" ");
        if !left.is_empty() {
            tracing::warn!(container = former.name, volumes = left, "the new version stores elsewhere, so these volumes keep what the previous one stored until `docker volume rm` removes them");
        }
        Ok(())
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_service_manager::runs::{Exit, ExitCause};
pub use zirbana_service_manager::supervision::{Reload, Signal};

pub use self::revision::Revision;
pub use self::specification::{Body, Provenance};
