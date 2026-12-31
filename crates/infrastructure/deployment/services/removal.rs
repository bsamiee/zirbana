use core::iter;
use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, ContainerSummary, HostConfig, Volume};
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use zirbana::names::Name;
use zirbana_docker::containers::Container;
use zirbana_docker::ports::{PublishedPort, publish};
use zirbana_docker::{ContainerSpec, Gateway, Label, Project, expiry::Lifetime};
use zirbana_valkey::Changes;

use super::containers::ServiceHost;
use super::{ServiceEngine, ServiceTarget, Terms, object_storage, postgres, valkey};
use crate::DeploymentError;
use crate::host::ownership::{Component, ServiceRole, service_engine};
use crate::machines::daemons::UnitName;
use crate::state::record::{Engine, Member, MemberRecord};
use crate::state::work::steps::operation_timeout;

// --- [VALUES] --------------------------------------------------------------------------

const AWAITING_ARCHIVE: [&str; 3] = ["wal_level=logical", "archive_mode=on", "archive_command="];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Reach {
    Answering,
    Running,
    Stopped,
}

#[derive(Debug)]
pub(crate) struct Occupants {
    containers: Vec<String>,
    reach: Reach,
}

impl Occupants {
    pub(crate) const fn is_running(&self) -> bool { !matches!(self.reach, Reach::Stopped) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceTarget<'_> {
    // --- [OCCUPANTS]

    pub(crate) fn is_isolated(project: &Project, name: &Name, labels: Option<&HashMap<String, String>>) -> bool {
        project.owns_invocation(labels, &project.container_name(name)) && Component::read(labels) == Some(Component::Service { instance: name.clone(), role: ServiceRole::Server })
    }

    pub(crate) async fn occupants(self) -> Result<Occupants, DeploymentError> {
        let Self { docker, stored } = self;
        let project = &docker.project;
        let name = stored.name;
        let volume = self.volume();
        let engine = Some(ServiceEngine::from(&self.stored.ownership()?.engine));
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
        let running = consumers.iter().filter(|(id, active)| *active && Some(id.as_str()) != helper);
        let mut owners = running.map(|(id, _)| listed.iter().find(|held| held.id.as_ref() == Some(id) && holds(held)).ok_or_else(|| self.occupied(id)));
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

    fn occupied(self, id: &str) -> DeploymentError { DeploymentError::refused(self.stored.name, format!("container {id} is using volume {}", self.volume())) }

    async fn vacate(self, Occupants { containers, .. }: &Occupants) -> Result<(), DeploymentError> {
        let units = [UnitName::Member, UnitName::Router].into_iter().filter(|_| self.stored.member.slot.is_some());
        for unit in units {
            unit(self.stored.name.to_string()).dismiss(self.docker.host().machine.clone(), &self.docker.project).await?;
        }
        Ok(self.docker.remove_owned(containers.iter().map(String::as_str)).await?)
    }

    // --- [CONTENTS]

    pub(crate) async fn reached<T>(self, occupants: &Occupants, work: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        match occupants.reach {
            Reach::Answering => work(self).await,
            Reach::Running | Reach::Stopped => self.alone(occupants, work).await,
        }
    }

    pub(crate) async fn discard(self, shares: BTreeSet<&str>) -> BTreeMap<&str, Result<(), DeploymentError>> {
        match self.stored.ownership().map(|ownership| &ownership.engine) {
            Ok(Engine::Postgres(_)) => {
                let discarding = async { postgres::discard(&self.administration()?, self.stored.instance, &shares).await };
                alike(&shares, discarding.await)
            }
            Ok(Engine::ObjectStorage(_)) => {
                let discarding = stream::iter(shares).map(async |share| (share, object_storage::connected(self, async |server| Ok(server.remove(share, [share]).await?)).await));
                discarding.buffer_unordered(self.docker.concurrency.get()).collect().await
            }
            Ok(Engine::KeyValue(_)) => alike(&shares, valkey::change(self, &Changes { retired_namespaces: shares.clone(), erased_namespaces: shares.clone(), .. }).await),
            Ok(engine @ Engine::ReverseProxy) => alike(&shares, Err(DeploymentError::refused(self.stored.name, format!("{engine} keeps no data of its own")))),
            Err(unrecorded) => alike(&shares, Err(unrecorded.into())),
        }
    }

    pub(crate) async fn erase(self, occupants: &Occupants, volume: Option<&Volume>) -> Result<(), DeploymentError> {
        self.vacate(occupants).await?;
        match volume {
            Some(volume) => Ok(self.docker.remove_observed_volume(volume).await?),
            None => Ok(()),
        }
    }

    // --- [ISOLATION]

    async fn alone<T>(self, occupants: &Occupants, work: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let Self { docker, stored } = self;
        let spec = self.isolated(docker.daemon().await?.gateway)?;
        self.vacate(occupants).await?;
        let serving = async |started: &Container| {
            let ports = started.served().filter_map(|published| Some((published.container.number, published.port?))).collect();
            work(ServiceTarget { stored: MemberRecord { member: &Member { ports, ..stored.member.clone() }, ..stored }, ..self }).await
        };
        docker.isolated(&spec, serving).await
    }

    fn isolated(self, gateway: Gateway) -> Result<ContainerSpec, DeploymentError> {
        let Self { docker, stored } = self;
        let project = &docker.project;
        let engine = ServiceEngine::from(&stored.ownership()?.engine);
        let server = self.service(&ServiceHost { gateway, .. }, Terms { .. })?.container;
        let published = publish(engine.ports().iter().map(|&port| PublishedPort::tcp(port, Ipv4Addr::LOCALHOST.into(), None)));
        let within = SignedDuration::try_from(operation_timeout(&stored.instance.address(stored.name))).unwrap_or(SignedDuration::MAX);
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
