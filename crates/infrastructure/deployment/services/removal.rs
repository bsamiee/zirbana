use core::iter;
use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, ContainerSummary, HostConfig, Volume};
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use zirbana::names::Name;
use zirbana_docker::containers::Container;
use zirbana_docker::ports::{PublishedPort, publish};
use zirbana_docker::{ContainerSpec, Gateway, Label, Project, expiry::Lifetime};
use zirbana_valkey::Changes;

use super::{ServiceEngine, ServiceHost, ServiceTarget, object_storage, postgres, valkey};
use crate::DeploymentError;
use crate::containers::volumes::RecordedVolume;
use crate::errors::refused;
use crate::host::ownership::{Component, ServiceRole, service_engine};
use crate::host::paths::EngineHome;
use crate::machines::daemons::UnitName;
use crate::state::Snapshot;
use crate::state::record::{Member, MemberRecord};
use crate::state::work::steps::operation_timeout;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Occupants {
    containers: Vec<String>,
    reach: Reach,
}

impl Occupants {
    pub(crate) const fn is_running(&self) -> bool { !matches!(self.reach, Reach::Stopped) }
}

#[derive(Debug, Clone, Copy)]
enum Reach {
    Answering,
    Running,
    Stopped,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceTarget<'_> {
    pub(crate) fn is_isolated(project: &Project, name: &Name, labels: Option<&HashMap<String, String>>) -> bool {
        project.owns_invocation(labels, &project.container_name(name)) && Component::read(labels) == Some(Component::Service { instance: name.clone(), role: ServiceRole::Server })
    }

    pub(crate) async fn observe(self, state: &Snapshot) -> Result<(Option<Container>, Option<Volume>), DeploymentError> {
        let Self { docker, stored } = self;
        let (unit, engine) = (self.container(), stored.ownership()?.engine);
        let refuse = |reason: String| refused(&stored.address(), reason);
        let container = docker.container(&unit).await?;
        let is_ours = |held: &Container| docker.project.owns(held.labels()) && service_engine(held.labels()) == Some(engine);
        container.as_ref().is_none_or(is_ours).ok_or_else(|| refuse(format!("container {unit} belongs to another service")))?;
        let Some(recorded) = state.member_volume(stored) else { return Ok((container, None)) };
        let volume = RecordedVolume::of(state, recorded, None)?.observe(docker, EngineHome::System).await?;
        let volume = volume.ok_or_else(|| refuse(format!("volume {} is absent", recorded.name())))?;
        let is_mounted = container.as_ref().filter(|held| held.is_running()).is_none_or(|held| held.volumes().any(|name| name == volume.name));
        (is_mounted && self.volume() == volume.name).ok_or_else(|| refuse(format!("container {unit} does not mount its recorded volume {}", volume.name)))?;
        Ok((container, Some(volume)))
    }

    pub(crate) async fn occupants(self) -> Result<Occupants, DeploymentError> {
        let Self { docker, stored } = self;
        let project = &docker.project;
        let name = stored.name;
        let volume = self.volume();
        let engine = Some(self.stored.ownership()?.engine);
        let [server, pooler] = [ServiceRole::Server, ServiceRole::Pooler].map(|role| Some(Component::Service { instance: name.clone(), role }));
        let canonical = self.container();
        let (listed, current, consumers) = tokio::join!(docker.summaries(), docker.container(&canonical), docker.volume_consumers(&volume));
        let (listed, current, consumers) = (listed?, current?, consumers?);
        let helper = current.as_ref().filter(|held| Self::is_isolated(project, name, held.labels()) && service_engine(held.labels()) == engine && held.volumes().any(|held| held == volume));
        let helper = helper.map(|held| held.id.as_str());
        let holds = |held: &ContainerSummary| {
            service_engine(held.labels.as_ref()) == engine && Component::read(held.labels.as_ref()) == server && held.mounts.iter().flatten().any(|mount| mount.name.as_ref() == Some(&volume))
        };
        let pools = |held: &ContainerSummary| Component::read(held.labels.as_ref()) == pooler;
        let running = consumers.iter().filter(|held| held.is_active() && Some(held.id.as_str()) != helper).map(|held| &held.id);
        let mut owners = running.map(|id| listed.iter().find(|held| held.id.as_ref() == Some(id) && holds(held)).ok_or_else(|| self.occupied(id)));
        let reach = match (owners.next().transpose()?, owners.next().transpose()?) {
            (None, _) => Reach::Stopped,
            (_, Some(other)) => return Err(self.occupied(other.id.as_deref().unwrap_or(&canonical))),
            (Some(server), None)
                if current.as_ref().is_some_and(|held| {
                    server.id.as_ref() == Some(&held.id) && held.is_running() && held.served().any(|port| port.port.is_some() && stored.member.ports.get(&port.container.number) == port.port.as_ref())
                }) =>
                Reach::Answering,
            (Some(_), None) => Reach::Running,
        };
        let containers = listed.into_iter().filter(|held| holds(held) || pools(held)).filter_map(|held| held.id).chain(helper.map(str::to_owned)).collect();
        Ok(Occupants { containers, reach })
    }

    pub(crate) async fn reached<T>(self, occupants: &Occupants, work: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let Self { docker, stored } = self;
        if matches!(occupants.reach, Reach::Answering) {
            return work(self).await;
        }
        let spec = self.isolated(docker.daemon().await?.gateway)?;
        self.vacate(occupants).await?;
        let serving = async |started: &Container| {
            let ports = started.served().filter_map(|published| Some((published.container.number, published.port?))).collect();
            work(ServiceTarget { stored: MemberRecord { member: &Member { ports, ..stored.member.clone() }, ..stored }, ..self }).await
        };
        docker.isolated(&spec, serving).await
    }

    pub(crate) async fn discard(self, shares: BTreeSet<&str>) -> BTreeMap<&str, Result<(), DeploymentError>> {
        match self.stored.ownership().map(|ownership| ownership.engine) {
            Ok(ServiceEngine::Postgres) => {
                let discarding = async { postgres::discard(&self.administration()?, self.stored.instance, &shares).await };
                alike(&shares, discarding.await)
            }
            Ok(ServiceEngine::ObjectStorage(_)) => {
                let discarding = stream::iter(shares).map(async |share| (share, object_storage::connected(self, async |server| Ok(server.remove(share, [share]).await?)).await));
                discarding.buffer_unordered(self.docker.concurrency.get()).collect().await
            }
            Ok(ServiceEngine::KeyValue(_)) => alike(&shares, valkey::change(self, &Changes { retired_namespaces: shares.clone(), erased_namespaces: shares.clone(), .. }).await),
            Ok(engine @ (ServiceEngine::Traefik | ServiceEngine::Zitadel)) => alike(&shares, Err(DeploymentError::refused(self.stored.name, format!("{engine} keeps no data of its own")))),
            Err(unrecorded) => alike(&shares, Err(unrecorded.into())),
        }
    }

    pub(crate) async fn erase(self, occupants: &Occupants, volume: Option<&Volume>) -> Result<(), DeploymentError> {
        self.vacate(occupants).await?;
        Ok(OptionFuture::from(volume.map(|volume| self.docker.remove_observed_volume(volume))).await.transpose().map(drop)?)
    }

    fn occupied(self, id: &str) -> DeploymentError { DeploymentError::refused(self.stored.name, format!("container {id} is using volume {}", self.volume())) }

    async fn vacate(self, Occupants { containers, .. }: &Occupants) -> Result<(), DeploymentError> {
        let units = [UnitName::Member, UnitName::Router].into_iter().filter(|_| self.stored.member.slot.is_some());
        for unit in units {
            unit(self.stored.name.to_string()).dismiss(self.docker.host().machine.clone(), &self.docker.project).await?;
        }
        Ok(self.docker.remove_owned(containers.iter().map(String::as_str)).await?)
    }

    fn isolated(self, gateway: Gateway) -> Result<ContainerSpec, DeploymentError> {
        const AWAITING_ARCHIVE: [&str; 3] = ["wal_level=logical", "archive_mode=on", "archive_command="];
        let Self { docker, stored } = self;
        let project = &docker.project;
        let engine = stored.ownership()?.engine;
        let server = self.service(&ServiceHost { gateway, .. })?.container;
        let published = publish(engine.port().map(|port| PublishedPort::tcp(port, Ipv4Addr::LOCALHOST.into(), None)));
        let within = SignedDuration::try_from(operation_timeout(&stored.address())).unwrap_or(SignedDuration::MAX);
        let lifetime = Lifetime { time: within, renews_on_activity: false };
        let labels = server.body.0.labels.into_iter().flatten().chain([(project.namespace.key(Label::Invocation), server.name.clone())]);
        let awaiting = (engine == ServiceEngine::Postgres).then_some(AWAITING_ARCHIVE).into_iter().flatten().flat_map(|setting| ["-c".to_owned(), setting.to_owned()]);
        let body = ContainerCreateBody {
            cmd: server.body.0.cmd.map(|command| command.into_iter().chain(awaiting).collect()),
            exposed_ports: Some(published.keys().cloned().sorted().collect()),
            labels: Some(labels.collect()),
            host_config: Some(HostConfig { network_mode: None, port_bindings: Some(published), restart_policy: None, ..server.body.0.host_config.unwrap_or_default() }),
            networking_config: None,
            ..server.body.0
        };
        Ok(ContainerSpec { body: body.into(), ..server }.expiring(&project.namespace, lifetime, lifetime.after(Timestamp::now())))
    }
}

pub(crate) fn alike<'share>(shares: &BTreeSet<&'share str>, outcome: Result<(), DeploymentError>) -> BTreeMap<&'share str, Result<(), DeploymentError>> {
    iter::zip(shares.iter().copied(), iter::repeat(outcome)).collect()
}
