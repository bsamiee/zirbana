use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeSet;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, MountVolumeOptions, RestartPolicy, RestartPolicyNameEnum};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use zirbana::app::process::Lifecycle;
use zirbana::container::Container;
use zirbana::errors::{Site, repeated};
use zirbana::reference::{Address, Id, Segment};
use zirbana_docker::ports::{PublishedPort, publish, requested};
use zirbana_docker::projects::Observation;
use zirbana_docker::{ContainerSpec, DockerError, Gateway, Owner, Project, ProjectClient, SharedNetwork};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::docker;
use zirbana_postgres::installation::Installation;
use zirbana_service_manager::supervision::{Logs, Stop};

use super::ServiceTarget;
use super::operations::{Installing, OperationPart};
use crate::DeploymentError;
use crate::containers::Base;
use crate::host::ownership::{Component, NAMESPACE, ServiceRole, WorkloadLabel, network_alias};
use crate::state::record::{InstanceRecord, MemberRecord};
use crate::state::volumes::VolumeSource;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum ServiceLifetime<'owner> {
    Session { owner: &'owner Owner, durable: &'owner BTreeSet<String> },
    Durable,
    Disposable { owner: &'owner Owner },
    Restartable { owner: &'owner Owner },
}

impl ServiceLifetime<'_> {
    pub(super) const fn storage(self) -> docker::Storage {
        match self {
            Self::Session { .. } | Self::Durable => docker::Storage::Durable,
            Self::Disposable { .. } => docker::Storage::Memory,
            Self::Restartable { .. } => docker::Storage::Unsynced,
        }
    }

    pub(super) fn volume(self, name: String) -> Option<String> {
        match self {
            Self::Session { .. } | Self::Durable => Some(name),
            Self::Disposable { .. } | Self::Restartable { .. } => None,
        }
    }

    const fn stop_timeout(self, role: ServiceRole) -> Option<i64> {
        match (self, role) {
            (Self::Disposable { .. }, _) | (Self::Restartable { .. }, ServiceRole::Pooler | ServiceRole::Router) => Some(1),
            (Self::Restartable { .. }, ServiceRole::Server) | (Self::Session { .. } | Self::Durable, _) => None,
        }
    }

    fn host(self, project: &Project, unit: &str, host: HostConfig) -> (Option<Owner>, HostConfig) {
        let removed = |host: HostConfig| HostConfig { auto_remove: Some(true), restart_policy: None, ..host };
        match self {
            Self::Session { owner, durable } if !durable.contains(unit) => (Some(owner.clone()), removed(host)),
            Self::Session { .. } | Self::Durable => (project.owner.clone(), host),
            Self::Disposable { owner } => (Some(owner.clone()), removed(host)),
            Self::Restartable { owner } => (Some(owner.clone()), HostConfig { restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() }), ..host }),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ServiceHost<'host> {
    pub(crate) gateway: Gateway,
    pub(crate) lifetime: ServiceLifetime<'host>,
    pub(crate) addresses: &'host [IpAddr] = &[],
    pub(crate) unencrypted: &'host BTreeSet<IpAddr> = const { &BTreeSet::new() },
}

#[derive(Debug)]
pub(crate) struct ServiceInstance<'record> {
    pub(super) stored: MemberRecord<'record>,
    pub(super) engine: ServiceEngine,
    pub(crate) containers: NEVec<ContainerSpec>,
    pub(super) networks: NEVec<String>,
    pub(super) peers: Vec<SharedNetwork>,
    pub(super) postgres: Option<(docker::Configuration, Installation)>,
    pub(super) has_certificate: bool,
}

impl ServiceInstance<'_> {
    pub(super) fn address(&self) -> Address { self.stored.instance.address(self.stored.name) }

    pub(super) fn units(&self) -> impl Iterator<Item = String> { self.containers.iter().flat_map(|spec| [spec.image.reference.whole(), spec.name.clone()]) }

    fn ports(&self) -> Result<Vec<NonZero<u16>>, PlanError> {
        let MemberRecord { stored, member, .. } = self.stored;
        let required = self.engine.ports().iter().map(|port| member.ports.get(port).copied().ok_or_else(|| PlanError::unpublished(stored.name, &[*port])));
        required.chain(self.engine.tls_port().and_then(|port| member.ports.get(&port)).into_iter().chain(member.fronts.values()).copied().map(Ok)).collect()
    }

    fn assembled(self, project: &Project, ServiceHost { gateway, lifetime, addresses, unencrypted }: ServiceHost<'_>) -> Result<Self, DeploymentError> {
        let (MemberRecord { stored: InstanceRecord { name, instance }, member, .. }, engine) = (self.stored, self.engine);
        let unit = project.container_name(name);
        let assembled = self.containers.into_nonempty_iter().map(|container| {
            let role = ServiceRole::of(engine).iter().copied().find(|role| role.alias(name) == container.identity);
            let role = role.ok_or_else(|| DockerError::Missing { subject: format!("role of {} in {name}", container.identity) })?;
            let is_server = role == ServiceRole::Server;
            let volume = member.volume.as_ref().filter(|_| is_server);
            let row = Container {
                id: Id::parse_name(&container.identity)?,
                image: (),
                keep: Lifecycle { stop: Stop::default(), .. },
                logs: Logs::default(),
                on: (),
                memory: instance.memory.filter(|_| is_server),
                cpus: instance.cpus.filter(|_| is_server),
                ..
            };
            let body = container.body.0;
            let (owner, host) = lifetime.host(project, &unit, body.host_config.unwrap_or_default());
            let mounted = |mount: Mount| match volume {
                Some(VolumeSource { volume, subpath, .. }) if mount.typ == Some(MountType::VOLUME) => {
                    let options = MountVolumeOptions { subpath: subpath.clone(), ..mount.volume_options.unwrap_or_default() };
                    Mount { source: Some(volume.clone()), volume_options: Some(options), ..mount }
                }
                _ => mount,
            };
            let bindings = requested(Some(&host)).filter(|binding| binding.port.is_some());
            let fronts = member.fronts.values().copied().collect::<BTreeSet<_>>();
            let bindings = bindings.flat_map(|binding| {
                let reached = addresses.iter().filter(|_| binding.port.is_none_or(|port| !fronts.contains(&port)));
                iter::once(binding).chain(reached.map(move |&address| PublishedPort { address: Some(address), ..binding })).collect_vec()
            });
            let tls = engine.tls_port().filter(|_| is_server).and_then(|port| Some((port, *member.ports.get(&port)?)));
            let encrypted = tls.into_iter().cartesian_product(unencrypted).map(|((port, number), &address)| PublishedPort::tcp(port, address, Some(number)));
            let port_bindings = publish(bindings.chain(encrypted).sorted_unstable().dedup());
            let mounts = host.mounts.map(|mounts| mounts.into_iter().map(mounted).collect());
            let body = ContainerCreateBody {
                labels: Some(is_server.then(|| (NAMESPACE.key(WorkloadLabel::ServiceEngine), engine.to_string())).into_iter().collect()),
                stop_timeout: lifetime.stop_timeout(role).or(body.stop_timeout),
                host_config: Some(HostConfig { mounts, port_bindings: (!port_bindings.is_empty()).then_some(port_bindings), ..host }),
                ..body
            };
            let component = Component::Service { instance: name.clone(), role };
            let alias = Some(network_alias(project, &container.identity));
            let base = Base { project, component, gateway, image: &container.image, networks: self.networks.clone(), alias, body };
            let ContainerSpec { name, identity, body, .. } = base.spec(&row)?;
            let existing_volumes = volume.into_iter().map(|source| source.volume.clone()).collect();
            Ok::<_, DeploymentError>(ContainerSpec { name, identity, owner, body, existing_volumes, ..container }.sharing(project, self.peers.iter().cloned()))
        });
        let containers = assembled.collect::<Result<NEVec<_>, _>>()?;
        Ok(Self { containers, ..self })
    }

    pub(super) async fn pending_restart(&self, docker: &ProjectClient, observed: &Observation) -> Result<Option<String>, DeploymentError> {
        let Some((configuration, _)) = &self.postgres else { return Ok(None) };
        let server = ServiceTarget { docker, stored: self.stored }.postgres()?;
        Ok(server.needs_restart(self.containers.first(), configuration, observed).await?)
    }

    pub(super) fn installing(self) -> (NEVec<ContainerSpec>, (Address, OperationPart)) {
        let (owner, MemberRecord { stored: InstanceRecord { name, instance }, machine, member }) = (self.address(), self.stored);
        let keeps_volumes = member.volume.is_none() && instance.keeps_data();
        let mounts = self.containers.iter().filter(|_| keeps_volumes).flat_map(|spec| spec.body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()));
        let volumes = mounts.filter(|mount| mount.typ == Some(MountType::VOLUME)).filter_map(|mount| Some((mount.target.clone()?, mount.source.clone()?))).collect();
        let server = Installing { name: name.clone(), machine: machine.cloned(), postgres: self.postgres, has_certificate: self.has_certificate, volumes };
        (self.containers, (owner, OperationPart { server: Some(server), ..OperationPart::default() }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn assemble<'record>(
    project: &Project,
    host: ServiceHost<'_>,
    services: Vec<ServiceInstance<'record>>,
    declared: &[Container<Lifecycle<NonZero<u16>>>],
) -> Result<Vec<ServiceInstance<'record>>, DeploymentError> {
    let sites = services.iter().map(|instance| (Site::from(Segment::Instance(instance.stored.name.clone())), instance)).collect::<Vec<_>>();
    let containers = sites.iter().flat_map(|(site, instance)| instance.containers.iter().map(move |container| (container.identity.as_str(), site.clone())));
    let names = declared.iter().map(|container| (container.id.name().as_ref(), Site::from(&container.id))).chain(containers);
    let ports = sites.iter().map(|(site, instance)| Ok(instance.ports()?.into_iter().map(move |port| (port, site.clone())))).collect::<Result<Vec<_>, PlanError>>()?;
    let clashes = iter::chain(
        repeated(names, |name| format!("another container is named `{name}`")),
        repeated(ports.into_iter().flatten(), |port| format!("port {port} is recorded for more than one container")),
    );
    NEVec::try_from_vec(clashes.collect()).map_or(Ok(()), |refusals| Err(PlanError::Refused(refusals)))?;
    services.into_iter().map(|service| service.assembled(project, host)).collect()
}
