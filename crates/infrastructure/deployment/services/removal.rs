use core::{mem::DropGuard, net::Ipv4Addr, time::Duration};
use std::collections::HashMap;

use bollard::models::{ContainerCreateBody, ContainerSummary, HostConfig, Volume};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use tokio::runtime::Handle;
use zirbana::names::Name;
use zirbana_docker::containers::ports::{PublishedPort, publish, served};
use zirbana_docker::containers::{id_of, is_running, labels};
use zirbana_docker::{ContainerSpec, DockerError, Gateway, Label, Project, expiry::Lifetime};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::POOLER_PORT;
use zirbana_valkey::Changes;

use super::containers::{ServiceLifetime, specs};
use super::traefik::Overwrites;
use super::{ServiceTarget, object_storage, valkey};
use crate::DeploymentError;
use crate::changes::operation_timeout;
use crate::host::ownership::{Component, ServiceRole, WorkloadLabel, labelled};
use crate::state::record::{Instance, InstanceRecord};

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
        let Self { docker, project, stored: InstanceRecord { name, instance }, .. } = self;
        let volume = self.volume();
        let engine = self.stored.ownership()?.engine.to_string();
        let [server, pooler] = [ServiceRole::Server, ServiceRole::Pooler].map(|role| Some(Component::Service { instance: name.clone(), role }));
        let canonical = self.container();
        let (listed, current, consumers) = tokio::join!(docker.project_containers(project), docker.container(&canonical), docker.volume_consumers(&volume));
        let (listed, current, consumers) = (listed?, current?, consumers?);
        let helper = current.as_ref().filter(|held| {
            Self::is_isolated(project, name, labels(held))
                && labelled(labels(held), WorkloadLabel::ServiceEngine) == Some(engine.as_str())
                && held.mounts.iter().flatten().any(|mount| mount.name.as_ref() == Some(&volume))
        });
        let helper = helper.map(id_of).transpose()?;
        let holds = |held: &ContainerSummary| {
            labelled(held.labels.as_ref(), WorkloadLabel::ServiceEngine) == Some(engine.as_str())
                && Component::read(held.labels.as_ref()) == server
                && held.mounts.iter().flatten().any(|mount| mount.name.as_ref() == Some(&volume))
        };
        let pools = |held: &ContainerSummary| Component::read(held.labels.as_ref()) == pooler;
        let running = consumers.iter().filter(|(id, active)| *active && Some(id.as_str()) != helper);
        let mut owners = running.map(|(id, _)| listed.iter().find(|held| held.id.as_ref() == Some(id) && holds(held)).ok_or_else(|| self.occupied(id)));
        let reach = match (owners.next().transpose()?, owners.next().transpose()?) {
            (None, _) => Reach::Stopped,
            (_, Some(other)) => return Err(self.occupied(other.id.as_deref().unwrap_or(&canonical))),
            (Some(server), None)
                if current.as_ref().is_some_and(|held| {
                    held.id == server.id && is_running(held) && served(held).any(|port| port.port.is_some() && instance.ports.get(&port.container.number) == port.port.as_ref())
                }) =>
                Reach::Answering,
            (Some(_), None) => Reach::Running,
        };
        let containers = listed.into_iter().filter(|held| holds(held) || pools(held)).filter_map(|held| held.id).chain(helper.map(str::to_owned)).collect();
        Ok(Occupants { containers, reach })
    }

    fn occupied(self, id: &str) -> DeploymentError { DeploymentError::Unsupported { target: self.stored.name.clone(), reason: format!("container {id} is using volume {}", self.volume()) } }

    async fn vacate(self, Occupants { containers, .. }: &Occupants) -> Result<(), DeploymentError> {
        Ok(self.docker.remove_each(self.project, containers.iter().map(String::as_str), self.bound).await?)
    }

    // --- [CONTENTS]

    pub(crate) async fn reached<T>(self, occupants: &Occupants, work: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        match occupants.reach {
            Reach::Answering => work(self).await,
            Reach::Running | Reach::Stopped => self.alone(occupants, work).await,
        }
    }

    pub(crate) async fn dispose(self, share: &str) -> Result<(), DeploymentError> {
        match self.stored.ownership()?.engine {
            ServiceEngine::Postgres => super::postgres::discard(self, [share]).await,
            ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => object_storage::dispose(self, share).await,
            ServiceEngine::Redis | ServiceEngine::Valkey => valkey::change(self, &Changes { retired_namespaces: vec![share], erased_namespaces: vec![share], .. }).await,
            engine => Err(DeploymentError::Unsupported { target: self.stored.name.clone(), reason: format!("{engine} keeps no data of its own") }),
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
        let Self { docker, stored: InstanceRecord { name, instance }, .. } = self;
        let spec = self.isolated(docker.daemon().await?.gateway)?;
        self.vacate(occupants).await?;
        let runtime = Handle::current();
        let id = DropGuard::new(docker.create(&spec).await?, |id| {
            let client = docker.clone();
            docker.release_later(&runtime, async move {
                client.stop_and_remove(&id).await.unwrap_or_else(|error| tracing::warn!(%error, %id, "could not retire the isolated server"));
            });
        });
        let worked = async {
            docker.populate(&spec, &id).await?;
            if let Some((consumer, _)) = docker.volume_consumers(&self.volume()).await?.into_iter().find(|(_, active)| *active) {
                return Err(self.occupied(&consumer));
            }
            docker.start(&spec, &id).await?;
            let started = docker.container(&id).await?.ok_or_else(|| DockerError::Missing { subject: format!("container {}", spec.name) })?;
            let ports = served(&started).filter_map(|published| Some((published.container.number, published.port?))).collect();
            work(ServiceTarget { stored: InstanceRecord { name, instance: &Instance { ports, ..instance.clone() } }, ..self }).await
        };
        let result = DeploymentError::cleaned(worked.await, docker.stop_and_remove(&id).await.map_err(DeploymentError::from));
        drop(DropGuard::dismiss(id));
        result
    }

    fn isolated(self, gateway: Gateway) -> Result<ContainerSpec, DeploymentError> {
        let Self { project, stored: InstanceRecord { name, instance }, .. } = self;
        let service = self.service(ServiceLifetime::Durable, Overwrites::Refused)?;
        let engine = service.engine;
        let missing = || DeploymentError::from(DockerError::missing(format!("container of {name}")));
        let server = specs(project, vec![service], &[], gateway, ServiceLifetime::Durable)?.into_iter().flatten().next().ok_or_else(missing)?;
        let ports = instance.ports.keys().filter(|&&port| engine != ServiceEngine::Postgres || port != POOLER_PORT);
        let published = publish(ports.map(|&port| PublishedPort::tcp(port, Ipv4Addr::LOCALHOST.into(), None)));
        let lifetime = expiring(project, operation_timeout(&instance.address(name)))?;
        let labels = server.body.labels.into_iter().flatten().chain(lifetime).chain([(project.namespace.key(Label::Invocation), server.name.clone())]);
        let body = ContainerCreateBody {
            exposed_ports: Some(published.keys().cloned().sorted().collect()),
            labels: Some(labels.collect()),
            host_config: Some(HostConfig { network_mode: None, port_bindings: Some(published), restart_policy: None, ..server.body.host_config.unwrap_or_default() }),
            networking_config: None,
            ..server.body
        };
        Ok(ContainerSpec { body, ..server })
    }
}

fn expiring(project: &Project, within: Duration) -> Result<HashMap<String, String>, DockerError> {
    let lifetime = Lifetime::new(SignedDuration::try_from(within).unwrap_or(SignedDuration::MAX), false)?;
    Ok(lifetime.labels(&project.namespace, lifetime.after(Timestamp::now())))
}
