use core::{net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::{BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, ContainerSummary, ContainerSummaryStateEnum, HostConfig, Volume};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use zirbana::reference::{Id, Kind};
use zirbana_docker::containers::ports::{PublishedPort, publish, served};
use zirbana_docker::{ContainerSpec, DockerError, Gateway, Label, Project, expiry::Lifetime};
use zirbana_placement::catalog::{ServiceEngine, requirements, service_memory};
use zirbana_postgres::installation::{POOLER, POOLER_PORT};

use super::containers::{Definition, ServiceInstance, ServiceLifetime, specs};
use super::postgres::{configuration, invalid};
use super::{ServiceTarget, container, object_storage, valkey};
use crate::record::{Instance, InstanceRecord, Ownership};
use crate::{
    DeploymentError,
    changes::operation_timeout,
    containers::pinned,
    ownership::{WorkloadLabel, labelled, unit},
};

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

    pub(crate) async fn occupants(self) -> Result<Occupants, DeploymentError> {
        let Self { docker, project, stored: InstanceRecord { name, instance }, .. } = self;
        let (volume, pooler) = (self.volume(), unit(project, name, Some(POOLER))?);
        let listed = docker.project_containers(project).await?;
        let holds = |held: &ContainerSummary| {
            let owns = labelled(held.labels.as_ref(), Label::Name).and_then(|owner| owner.parse::<Id<{ Kind::Container }>>().ok()).is_some_and(|owner| owner.name() == name);
            owns && labelled(held.labels.as_ref(), WorkloadLabel::ServiceEngine).is_some() && held.mounts.iter().flatten().any(|mount| mount.name.as_ref() == Some(&volume))
        };
        let pools = |held: &ContainerSummary| held.names.iter().flatten().any(|alias| alias.trim_start_matches('/') == pooler);
        let running = listed.iter().filter(|held| held.state == Some(ContainerSummaryStateEnum::RUNNING) && (holds(held) || pools(held))).collect::<Vec<_>>();
        let published = running.iter().flat_map(|held| held.ports.iter().flatten()).filter_map(|port| NonZero::new(port.public_port?)).collect::<BTreeSet<_>>();
        let reach = match (running.iter().any(|held| holds(held)), instance.ports.values().any(|port| published.contains(port))) {
            (true, true) => Reach::Answering,
            (true, false) => Reach::Running,
            (false, _) => Reach::Stopped,
        };
        Ok(Occupants { containers: listed.into_iter().filter(|held| holds(held) || pools(held)).filter_map(|held| held.id).collect(), reach })
    }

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
            ServiceEngine::Postgres => Ok(self.postgres()?.drop_database(share, &self.stored.instance.database_roles(share)).await?),
            ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => object_storage::dispose(self, share).await,
            ServiceEngine::Redis | ServiceEngine::Valkey => valkey::connected(self, async |server| Ok(server.clear(share).await?)).await,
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
        let worked = async {
            let id = docker.create(&spec).await?;
            docker.upload(&id, &spec.uploads).await?;
            docker.start(&spec, &id).await?;
            let started = docker.container(&id).await?.ok_or_else(|| DockerError::Missing { subject: format!("container {}", spec.name) })?;
            let ports = served(&started).filter_map(|published| Some((published.container.number, published.port?))).collect();
            work(ServiceTarget { stored: InstanceRecord { name, instance: &Instance { ports, ..instance.clone() } }, ..self }).await
        };
        DeploymentError::cleaned(worked.await, docker.stop_and_remove(&spec.name).await.map_err(DeploymentError::from))
    }

    fn isolated(self, gateway: Gateway) -> Result<ContainerSpec, DeploymentError> {
        let Self { project, stored: InstanceRecord { name, instance }, .. } = self;
        let Ownership { category, engine, .. } = *self.stored.ownership()?;
        let unsupported = || DeploymentError::Unsupported { target: name.clone(), reason: format!("{engine} cannot run on a machine for {category}") };
        let requirements = requirements(category, engine).ok_or_else(unsupported)?;
        requirements.secrets.iter().try_for_each(|&secret| self.stored.secret(secret).map(drop))?;
        let memory = instance.memory.or_else(|| service_memory(category, engine));
        let (image, containers) = match &instance.postgres {
            Some(installation) => {
                let configuration = configuration(installation, &instance.startup, memory).map_err(invalid(name))?;
                let containers = self.postgres()?.containers(&configuration)?;
                (configuration.image, Definition::Specified(containers))
            }
            None => (pinned(engine.image()), Definition::Described(Box::new(container(engine, category, memory, self.stored)?.ok_or_else(unsupported)?))),
        };
        let recorded = ServiceInstance { stored: self.stored, image, category, engine, containers };
        let server = specs(project, vec![recorded], &[], gateway, ServiceLifetime::Durable)?.into_iter().flatten().next().ok_or_else(unsupported)?;
        let ports = instance.ports.keys().filter(|&&port| engine != ServiceEngine::Postgres || port != POOLER_PORT);
        let published = publish(ports.map(|&port| PublishedPort::tcp(port, Ipv4Addr::LOCALHOST.into(), None)));
        let body = ContainerCreateBody {
            exposed_ports: Some(published.keys().cloned().sorted().collect()),
            labels: Some(expiring(project, operation_timeout(&instance.address(name)))?),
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
