use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, HashMap};

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, HostConfig, PortBinding};
use itertools::Itertools;
use zirbana_docker::containers::is_running;
use zirbana_docker::containers::ports::bindings;
use zirbana_docker::{ContainerSpec, DockerError, Gateway};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{ServiceEngine, requirements};
use zirbana_placement::postgres::PORT;

use super::containers::{Definition, ServiceInstance, ServiceLifetime, specs};
use super::postgres::{InstalledServer, invalid, role_names};
use super::{ServiceTarget, container, seaweedfs, valkey};
use crate::DeploymentError;
use crate::containers::pinned;
use crate::record::{Instance, InstanceRecord, Ownership};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceTarget<'_> {
    pub(crate) async fn reached<T>(self, held: Option<ContainerInspectResponse>, work: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        match held.filter(is_running) {
            Some(running) => self.published(&running, work).await,
            None => self.alone(work).await,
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

    fn ownership(&self) -> Result<&Ownership, PlanError> { self.stored.instance.ownership.as_deref().ok_or_else(|| PlanError::unrecorded(self.stored.name)) }

    async fn published<T>(self, running: &ContainerInspectResponse, work: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let InstanceRecord { name, instance } = self.stored;
        let live = bindings(running.network_settings.as_ref().and_then(|network| network.ports.as_ref()));
        let live = live.filter_map(|(inside, _, outside)| Some((inside.strip_suffix("/tcp")?.parse().ok()?, outside?)));
        let ports = instance.ports.iter().map(|(&inside, &outside)| (inside, outside)).chain(live).collect();
        work(ServiceTarget { stored: InstanceRecord { name, instance: &Instance { ports, ..instance.clone() } }, ..self }).await
    }

    async fn alone<T>(self, work: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let Self { docker, .. } = self;
        let spec = self.isolated(docker.daemon().await?.gateway)?;
        docker.remove(&spec.name).await?;
        let worked = async {
            docker.converge(&spec).await?;
            let started = docker.container(&spec.name).await?.ok_or_else(|| DockerError::Missing { subject: format!("container {}", spec.name) })?;
            self.published(&started, work).await
        };
        DeploymentError::cleaned(worked.await, docker.stop_and_remove(&spec.name).await.map_err(DeploymentError::from))
    }

    fn isolated(self, gateway: Gateway) -> Result<ContainerSpec, DeploymentError> {
        let Self { project, stored: InstanceRecord { name, instance }, .. } = self;
        let Ownership { category, engine, .. } = *self.ownership()?;
        let unsupported = || DeploymentError::Unsupported { target: name.clone(), reason: format!("{engine} cannot run on a machine for {category}") };
        let requirements = requirements(category, engine).ok_or_else(unsupported)?;
        requirements.secrets.iter().try_for_each(|&secret| self.stored.secret(secret).map(drop))?;
        let (image, containers, port) = match &instance.postgres {
            Some(installation) => {
                let installed = InstalledServer::new(installation, &BTreeMap::new(), (None, 1)).map_err(invalid(name))?;
                let containers = self.postgres()?.containers(&installed.configuration())?;
                (installed.image, Definition::Specified(containers), PORT)
            }
            None => {
                let container = container(engine, category, &instance.secrets).ok_or_else(unsupported)?;
                let port = container.port;
                (pinned(engine.image()), Definition::Described(Box::new(container)), port)
            }
        };
        let recorded = ServiceInstance { name: name.clone(), image, category, engine, volume: requirements.volume, containers, ports: &instance.ports };
        let set = specs(project, vec![recorded], &[], gateway, ServiceLifetime::Durable)?.into_iter().exactly_one().map_err(|_| unsupported())?;
        let ContainerSpec { body, .. } = set.first();
        let binding = PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: None };
        let target = format!("{port}/tcp");
        let host = HostConfig {
            network_mode: None,
            restart_policy: None,
            port_bindings: Some(HashMap::from([(target.clone(), Some(vec![binding]))])),
            ..body.host_config.clone().unwrap_or_default()
        };
        let body = ContainerCreateBody { exposed_ports: Some(vec![target]), networking_config: None, host_config: Some(host), ..body.clone() };
        Ok(ContainerSpec { body, ..set.first().clone() })
    }
}
