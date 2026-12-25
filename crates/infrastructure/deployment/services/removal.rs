use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, ContainerSummary, ContainerSummaryStateEnum, HostConfig, PortBinding};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use zirbana_docker::containers::ports::bindings;
use zirbana_docker::expiry::Lifetime;
use zirbana_docker::{ContainerSpec, DockerError, Gateway, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{ServiceEngine, requirements};
use zirbana_postgres::pgbouncer;

use super::containers::{Definition, ServiceInstance, ServiceLifetime, specs};
use super::postgres::{InstalledServer, invalid, role_names};
use super::{ServiceTarget, container, seaweedfs, valkey};
use crate::DeploymentError;
use crate::changes::within;
use crate::containers::pinned;
use crate::ownership::unit;
use crate::record::{Instance, InstanceRecord, Ownership};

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
        let (volume, pooler) = (self.container(), unit(project, name, Some(pgbouncer::NAME))?);
        let listed = docker.project_containers(project).await?;
        let holds = |held: &ContainerSummary| held.mounts.iter().flatten().any(|mount| mount.name.as_ref() == Some(&volume));
        let pools = |held: &ContainerSummary| held.names.iter().flatten().any(|alias| alias.trim_start_matches('/') == pooler);
        let running = listed.iter().filter(|held| held.state == Some(ContainerSummaryStateEnum::RUNNING)).collect::<Vec<_>>();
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
        match self.ownership()?.engine {
            ServiceEngine::Postgres => Ok(self.postgres()?.drop_database(share, &role_names(share)).await?),
            ServiceEngine::Seaweedfs => seaweedfs::dispose(self, share).await,
            ServiceEngine::Redis | ServiceEngine::Valkey => valkey::dispose(self, share).await,
            engine => Err(DeploymentError::Unsupported { target: self.stored.name.clone(), reason: format!("{engine} keeps no data of its own") }),
        }
    }

    pub(crate) async fn erase(self, occupants: &Occupants) -> Result<(), DeploymentError> {
        self.vacate(occupants).await?;
        Ok(self.docker.remove_volume(&self.container()).await?)
    }

    fn ownership(&self) -> Result<&Ownership, PlanError> { self.stored.instance.ownership.as_deref().ok_or_else(|| PlanError::unrecorded(self.stored.name)) }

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
            let live = bindings(started.network_settings.as_ref().and_then(|network| network.ports.as_ref()));
            let ports = live.filter_map(|(inside, _, outside)| Some((inside.strip_suffix("/tcp")?.parse().ok()?, outside?))).collect();
            work(ServiceTarget { stored: InstanceRecord { name, instance: &Instance { ports, ..instance.clone() } }, ..self }).await
        };
        DeploymentError::cleaned(worked.await, docker.stop_and_remove(&spec.name).await.map_err(DeploymentError::from))
    }

    fn isolated(self, gateway: Gateway) -> Result<ContainerSpec, DeploymentError> {
        let Self { project, stored: InstanceRecord { name, instance }, .. } = self;
        let Ownership { category, engine, .. } = *self.ownership()?;
        let unsupported = || DeploymentError::Unsupported { target: name.clone(), reason: format!("{engine} cannot run on a machine for {category}") };
        let requirements = requirements(category, engine).ok_or_else(unsupported)?;
        requirements.secrets.iter().try_for_each(|&secret| self.stored.secret(secret).map(drop))?;
        let (image, containers) = match &instance.postgres {
            Some(installation) => {
                let installed = InstalledServer::new(installation, &BTreeMap::new(), None).map_err(invalid(name))?;
                let containers = self.postgres()?.containers(&installed.configuration())?;
                (installed.image, Definition::Specified(containers))
            }
            None => (pinned(engine.image()), Definition::Described(Box::new(container(engine, category, None, &instance.secrets).ok_or_else(unsupported)?))),
        };
        let recorded = ServiceInstance { name: name.clone(), image, category, engine, volume: requirements.volume, containers, ports: &instance.ports };
        let server = specs(project, vec![recorded], &[], gateway, ServiceLifetime::Durable)?.into_iter().flatten().next().ok_or_else(unsupported)?;
        let loopback = PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: None };
        let published = instance.ports.keys().map(|port| (format!("{port}/tcp"), Some(vec![loopback.clone()]))).collect::<HashMap<_, _>>();
        let body = ContainerCreateBody {
            exposed_ports: Some(published.keys().cloned().sorted().collect()),
            labels: Some(expiring(project, &server.identity, within(&instance.address(name)))?),
            host_config: Some(HostConfig { network_mode: None, port_bindings: Some(published), restart_policy: None, ..server.body.host_config.unwrap_or_default() }),
            networking_config: None,
            ..server.body
        };
        Ok(ContainerSpec { body, ..server })
    }
}

fn expiring(project: &Project, identity: &str, within: Duration) -> Result<HashMap<String, String>, DockerError> {
    let time = SignedDuration::try_from(within)?;
    Ok(Lifetime::new(time, false)?.labels(project, identity, Timestamp::now().checked_add(time)?))
}
