use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::{num::NonZero, pin::pin, time::Duration};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use bollard::models::{ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, ContainerSummary, ContainerSummaryStateEnum, ContainerUpdateBody, RestartPolicyNameEnum, Volume};
use bollard::query_parameters::{ListContainersOptions, RemoveContainerOptions, RenameContainerOptions, WaitContainerOptions};
use bollard::{container::StartContainerResult, errors::Error};
use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::client::{Docker, ProjectClient, filters};
use crate::errors::{DockerError, allow_missing};
use crate::ownership::{Label, Namespace};
use crate::ports::{self, ContainerPort, PublishedPort};

// --- [MODULES] -------------------------------------------------------------------------

pub mod attachment;
pub mod comparison;
pub mod connections;
pub mod events;
pub mod exec;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("status {status}{}", cause.as_ref().map_or_default(|cause| format!(" ({cause})")))]
pub struct Exit {
    pub status: u32,
    pub cause: Option<ExitCause>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum ExitCause {
    #[display("it ran out of memory")]
    OutOfMemory,
    #[display("{_0}")]
    Engine(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartFailure {
    Network,
    Volume { device: PathBuf },
}

impl TryFrom<ContainerInspectResponse> for Container {
    type Error = DockerError;

    fn try_from(inspection: ContainerInspectResponse) -> Result<Self, DockerError> {
        let name = inspection.name.as_deref().unwrap_or_default().trim_start_matches('/').to_owned();
        let missing = |fact: &str| DockerError::missing(format!("{fact} of container {name}"));
        let id = inspection.id.clone().ok_or_else(|| missing("ID"))?;
        let recorded = inspection.state.as_ref().ok_or_else(|| missing("state"))?;
        let state = State::read(recorded).ok_or_else(|| missing("status"))?;
        let moment = |fact: &str, text: Option<&str>| instant(text).map_err(|source| DockerError::malformed(format!("{fact} of container {name}"), source));
        let (started, finished) = (moment("start time", recorded.started_at.as_deref())?, moment("end time", recorded.finished_at.as_deref())?);
        let restarts = inspection.restart_count.and_then(|count| u64::try_from(count).ok()).unwrap_or_default();
        Ok(Self { id, name, state, restarts, started, finished, inspection })
    }
}

impl Container {
    // --- [IDENTITY]

    pub fn labels(&self) -> Option<&HashMap<String, String>> { self.inspection.config.as_ref()?.labels.as_ref() }

    pub fn volumes(&self) -> impl Iterator<Item = &str> {
        self.inspection.mounts.iter().flatten().filter(|mount| mount.typ.as_deref() == Some("volume")).filter_map(|mount| mount.name.as_deref()).unique()
    }

    pub fn removes_itself(&self) -> bool { self.inspection.host_config.as_ref().is_some_and(|host| host.auto_remove == Some(true)) }

    // --- [LIFECYCLE]

    pub fn stop_timeout(&self) -> Option<Duration> { u64::try_from(self.inspection.config.as_ref()?.stop_timeout?).ok().map(Duration::from_secs) }

    pub const fn is_running(&self) -> bool { matches!(self.state, State::Running) }

    pub const fn is_active(&self) -> bool { matches!(self.state, State::Running | State::Paused | State::Restarting(_)) }

    pub(crate) fn ran(&self) -> Option<Duration> {
        let until = self.finished.filter(|finished| Some(*finished) >= self.started).unwrap_or_else(Timestamp::now);
        Duration::try_from(until.duration_since(self.started?)).ok()
    }

    pub const fn exit(&self) -> Option<&Exit> {
        match &self.state {
            State::Restarting(exit) | State::Exited(exit) | State::Removing(exit) | State::Dead(exit) => Some(exit),
            State::Created | State::Refused(_) | State::Running | State::Paused => None,
        }
    }

    pub fn has_ended(&self) -> bool {
        let State::Exited(exit) = &self.state else { return false };
        match self.inspection.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()?.name) {
            None | Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY) => true,
            Some(RestartPolicyNameEnum::ON_FAILURE) => exit.status == 0,
            Some(RestartPolicyNameEnum::ALWAYS | RestartPolicyNameEnum::UNLESS_STOPPED) => false,
        }
    }

    pub fn is_completed(&self) -> bool { self.has_ended() && self.exit().is_some_and(|exit| exit.status == 0) }

    pub const fn has_restarted(&self) -> bool { self.restarts > 0 || self.finished.is_some() }

    pub fn restarts_since(&self, earlier: &Self) -> u64 { self.restarts.checked_sub(earlier.restarts).unwrap_or(self.restarts) }

    pub fn start_failure(&self) -> Option<StartFailure> {
        let reason = self.inspection.state.as_ref()?.error.as_deref()?;
        let volume = reason.split_once("failed to mount local volume: mount ").and_then(|(_, mount)| mount.split_once(':'));
        let network = reason.contains("failed to set up container networking").then_some(StartFailure::Network);
        volume.map(|(device, _)| StartFailure::Volume { device: device.into() }).or(network)
    }

    // --- [PORTS]

    pub fn served(&self) -> impl Iterator<Item = PublishedPort> { ports::served(self.inspection.network_settings.as_ref().and_then(|settings| settings.ports.as_ref())) }

    pub fn occupied(&self) -> impl Iterator<Item = PublishedPort> { ports::requested(self.inspection.host_config.as_ref()).chain(self.served()) }

    pub(crate) fn drawn_ports(&self, namespace: &Namespace) -> impl Iterator<Item = NonZero<u16>> {
        namespace.value(self.labels(), Label::DrawnPorts).into_iter().flat_map(|drawn| drawn.split(',')).filter_map(|port| port.parse().ok())
    }

    pub fn endpoint(&self, port: NonZero<u16>, accepts: impl Fn(&IpAddr) -> bool) -> Option<SocketAddr> {
        self.served().filter(|published| published.container == ContainerPort::tcp(port)).filter_map(|published| published.socket()).find(|socket| accepts(&socket.ip()))
    }
}

impl State {
    fn read(state: &ContainerState) -> Option<Self> {
        let refusal = state.error.as_ref().filter(|reason| !reason.is_empty());
        match state.status? {
            ContainerStateStatusEnum::CREATED => Some(refusal.map_or(Self::Created, |reason| Self::Refused(reason.clone()))),
            ContainerStateStatusEnum::RUNNING | ContainerStateStatusEnum::STOPPING => Some(Self::Running),
            ContainerStateStatusEnum::PAUSED => Some(Self::Paused),
            ContainerStateStatusEnum::RESTARTING => Some(Self::Restarting(state.into())),
            ContainerStateStatusEnum::EXITED | ContainerStateStatusEnum::STOPPED => Some(Self::Exited(state.into())),
            ContainerStateStatusEnum::REMOVING => Some(Self::Removing(state.into())),
            ContainerStateStatusEnum::DEAD => Some(Self::Dead(state.into())),
            ContainerStateStatusEnum::EMPTY => None,
        }
    }
}

impl From<&ContainerState> for Exit {
    fn from(state: &ContainerState) -> Self {
        let killed = (state.oom_killed == Some(true)).then_some(ExitCause::OutOfMemory);
        Self { status: state.exit_code.map_or_default(exit_code), cause: killed.or_else(|| ExitCause::engine(state.error.clone())) }
    }
}

impl Exit {
    pub fn signal(&self) -> Option<i32> { self.status.checked_sub(128).filter(|signal| (1..=64).contains(signal)).map(u32::cast_signed) }
}

impl ExitCause {
    fn engine(reason: Option<String>) -> Option<Self> { reason.filter(|reason| !reason.is_empty()).map(Self::Engine) }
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
        const REQUESTS: usize = 8;
        let listed = self.containers(HashMap::new()).await?;
        let publishes = |summary: &&ContainerSummary| matches!(summary.state, Some(ContainerSummaryStateEnum::RUNNING | ContainerSummaryStateEnum::PAUSED));
        let (publishing, idle): (Vec<_>, Vec<_>) = listed.iter().partition(publishes);
        let idle = idle.into_iter().map(|summary| summary_id(summary).map(str::to_owned)).collect::<Result<Vec<_>, _>>()?;
        let inspecting = stream::iter(idle).map(async |id: String| self.container(&id).await).buffer_unordered(REQUESTS);
        let inspected = inspecting.try_collect::<Vec<_>>().await?.into_iter().flatten().collect::<Vec<_>>();
        let published = publishing.into_iter().flat_map(|summary| summary.ports.iter().flatten()).filter_map(|port| NonZero::new(port.public_port?));
        Ok(published.chain(published_ports(&inspected)).collect())
    }
}

pub fn names(summary: &ContainerSummary) -> impl Iterator<Item = &str> { summary.names.iter().flatten().map(|name| name.trim_start_matches('/')) }

pub fn published_ports(containers: &[Container]) -> BTreeSet<NonZero<u16>> { containers.iter().flat_map(Container::occupied).filter_map(|published| published.port).collect() }

pub(crate) fn summary_id(summary: &ContainerSummary) -> Result<&str, DockerError> {
    summary.id.as_deref().ok_or_else(|| DockerError::missing(format!("ID of container {}", names(summary).format(", "))))
}

pub(crate) fn instant(text: Option<&str>) -> Result<Option<Timestamp>, jiff::Error> {
    let at = text.filter(|text| !text.is_empty()).map(str::parse::<Timestamp>).transpose()?;
    Ok(at.filter(|at| *at > Timestamp::UNIX_EPOCH))
}

fn exit_code(status: i64) -> u32 { u32::try_from(status).unwrap_or(u32::MAX) }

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

    async fn recover_request<T>(&self, operation: &'static str, container: &str, answer: Result<T, Error>, recovered: impl FnOnce(&Container) -> Option<T>) -> Result<T, DockerError> {
        match answer {
            Ok(done) => Ok(done),
            Err(refused) => {
                let current = self.container(container).await.ok().flatten();
                let subject = current.as_ref().map_or(container, |current| &current.name);
                current.as_ref().and_then(recovered).ok_or_else(|| DockerError::operation(operation, subject)(refused))
            }
        }
    }
}

// --- [EXIT]

impl Docker {
    pub async fn wait_exit(&self, container: &str, options: Option<WaitContainerOptions>) -> Result<Exit, DockerError> {
        loop {
            let exit = self.wait_once(container, options.clone()).await?;
            match self.container(container).await? {
                Some(current) if current.is_active() => (),
                current => {
                    let recorded = current.as_ref().filter(|_| exit.status != 0).and_then(|current| current.exit()?.cause.clone());
                    break Ok(Exit { cause: exit.cause.or(recorded), ..exit });
                }
            }
        }
    }

    async fn wait_once(&self, container: &str, options: Option<WaitContainerOptions>) -> Result<Exit, DockerError> {
        let (status, error) = match pin!(self.api().wait_container(container, options)).try_next().await {
            Ok(Some(ended)) => (ended.status_code, ended.error.and_then(|error| error.message)),
            Err(Error::DockerContainerWaitError { error, code }) => (code, Some(error)),
            Ok(None) => return Err(DockerError::missing(container)),
            Err(source) => return Err(source.into()),
        };
        Ok(Exit { status: exit_code(status), cause: ExitCause::engine(error) })
    }
}

// --- [REMOVAL]

impl Docker {
    pub async fn stop_and_remove(&self, container: &str) -> Result<(), DockerError> {
        let Some(current) = self.container(container).await? else { return Ok(()) };
        let (docker, id, (anonymous, _)) = (self.clone(), current.id.clone(), self.volumes_of(&current).await?);
        let removing = async move {
            docker.stop(&id).await?;
            docker.remove_beside(&id, &anonymous).await
        };
        self.finishing(Box::pin(removing)).await
    }
}

impl ProjectClient {
    pub(crate) async fn retire(&self, container: &str) -> Result<(), DockerError> {
        let Some(former) = self.container(container).await? else { return Ok(()) };
        let (anonymous, named) = self.volumes_of(&former).await?;
        self.drain_and_stop(&former.id, Duration::MAX).await?;
        self.remove_beside(&former.id, &anonymous).await?;
        let names = named.into_iter().map(|volume| volume.name).collect::<Vec<_>>();
        if names.is_empty() {
            return Ok(());
        }
        let unused = iter::chain(filters("dangling", vec!["true".to_owned()]), filters("name", names.clone())).collect();
        let left = self.volumes(unused).await?.into_iter().map(|volume| volume.name).filter(|name| names.contains(name)).join(" ");
        if !left.is_empty() {
            tracing::warn!(container = former.name, volumes = left, "the new version stores elsewhere, so these volumes keep what the previous one stored until `docker volume rm` removes them");
        }
        Ok(())
    }
}

impl Docker {
    async fn remove_beside(&self, id: &str, anonymous: &[Volume]) -> Result<(), DockerError> {
        self.remove_by_force(id).await?;
        let removing = anonymous.iter().map(async |volume| match self.remove_observed_volume(volume).await {
            Err(in_use) if in_use.status() == Some(409) => Ok(()),
            removed => removed,
        });
        future::join_all(removing).await.into_iter().collect()
    }

    pub async fn remove(&self, container: &str) -> Result<(), DockerError> {
        match self.container(container).await? {
            Some(current) => self.remove_by_force(&current.id).await,
            None => Ok(()),
        }
    }

    pub async fn remove_stopped(&self, id: &str) -> Result<(), DockerError> {
        let options = RemoveContainerOptions { v: true, ..RemoveContainerOptions::default() };
        allow_missing(self.api().remove_container(id, Some(options)).await).map(drop)
    }

    pub(crate) async fn remove_by_force(&self, container: &str) -> Result<(), DockerError> {
        let options = RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() };
        match self.api().remove_container(container, Some(options)).await {
            Err(Error::DockerResponseServerError { status_code: 409, message }) if message.ends_with(" is already in progress") => self.wait_removed(container).await,
            removal => allow_missing(removal).map(drop),
        }
    }

    pub async fn wait_removed(&self, container: &str) -> Result<(), DockerError> {
        match self.wait_exit(container, Some(WaitContainerOptions { condition: "removed".to_owned() })).await {
            Err(gone) if gone.status() == Some(404) => Ok(()),
            ended => ended.map(drop),
        }
    }

    async fn volumes_of(&self, container: &Container) -> Result<(Vec<Volume>, Vec<Volume>), DockerError> {
        let volumes = future::join_all(container.volumes().map(|name| self.volume(name))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(volumes.into_iter().flatten().partition(|volume| volume.labels.contains_key(ANONYMOUS_VOLUME_LABEL)))
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_service_manager::supervision::{Reload, Signal};

pub use self::revision::Revision;
pub use self::specification::{Body, Provenance};
