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
use zirbana::reference::{Id, Segment};
use zirbana_docker::ports::{PublishedPort, publish, requested};
use zirbana_docker::{ContainerSpec, DockerError, Gateway, Owner, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::docker::Storage;
use zirbana_service_manager::supervision::{Logs, Stop};

use crate::DeploymentError;
use crate::containers::spec;
use crate::host::ownership::{Component, NAMESPACE, ServiceRole, WorkloadLabel};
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
    pub(super) const fn storage(self) -> Storage {
        match self {
            Self::Session { .. } | Self::Durable => Storage::Durable,
            Self::Disposable { .. } => Storage::Memory,
            Self::Restartable { .. } => Storage::Unsynced,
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

    fn host(self, project: &Project, unit: &str, host: HostConfig) -> (Project, HostConfig) {
        let owned = |owner: &Owner| project.clone().owned_by(owner.clone());
        let removed = |host: HostConfig| HostConfig { auto_remove: Some(true), restart_policy: None, ..host };
        match self {
            Self::Session { owner, durable } if !durable.contains(unit) => (owned(owner), removed(host)),
            Self::Session { .. } | Self::Durable => (project.clone(), host),
            Self::Disposable { owner } => (owned(owner), removed(host)),
            Self::Restartable { owner } => (owned(owner), HostConfig { restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() }), ..host }),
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
    pub(super) containers: NEVec<ContainerSpec>,
    pub(super) networks: NEVec<String>,
}

impl ServiceInstance<'_> {
    fn ports(&self) -> Result<Vec<NonZero<u16>>, PlanError> {
        let MemberRecord { stored, member, .. } = self.stored;
        let required = self.engine.ports().iter().map(|port| member.ports.get(port).copied().ok_or_else(|| PlanError::unpublished(stored.name, &[*port])));
        required.chain(self.engine.tls_port().and_then(|port| member.ports.get(&port)).into_iter().chain(member.fronts.values()).copied().map(Ok)).collect()
    }

    fn specs(self, project: &Project, ServiceHost { gateway, lifetime, addresses, unencrypted }: ServiceHost<'_>) -> Result<NEVec<ContainerSpec>, DeploymentError> {
        let Self { stored: MemberRecord { stored: InstanceRecord { name, instance }, member, .. }, engine, containers, networks } = self;
        let unit = project.container_name(name);
        let assembled = containers.into_nonempty_iter().map(|container| {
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
            let (project, host) = lifetime.host(project, &unit, body.host_config.unwrap_or_default());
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
            let ContainerSpec { project, name, identity, body, .. } = spec(&project, &component, &row, body, gateway, &container.image, &networks)?;
            Ok::<_, DeploymentError>(ContainerSpec { project, name, identity, body, existing_volumes: volume.into_iter().map(|source| source.volume.clone()).collect(), ..container })
        });
        assembled.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn specs(
    project: &Project,
    host: ServiceHost<'_>,
    instances: Vec<ServiceInstance<'_>>,
    declared: &[Container<Lifecycle<NonZero<u16>>>],
) -> Result<Vec<NEVec<ContainerSpec>>, DeploymentError> {
    let sites = instances.iter().map(|instance| (Site::from(Segment::Instance(instance.stored.name.clone())), instance)).collect::<Vec<_>>();
    let containers = sites.iter().flat_map(|(site, instance)| instance.containers.iter().map(move |container| (container.identity.as_str(), site.clone())));
    let names = declared.iter().map(|container| (container.id.name().as_ref(), Site::from(&container.id))).chain(containers);
    let ports = sites.iter().map(|(site, instance)| Ok(instance.ports()?.into_iter().map(move |port| (port, site.clone())))).collect::<Result<Vec<_>, PlanError>>()?;
    let clashes = iter::chain(
        repeated(names, |name| format!("another container is named `{name}`")),
        repeated(ports.into_iter().flatten(), |port| format!("port {port} is recorded for more than one container")),
    );
    NEVec::try_from_vec(clashes.collect()).map_or(Ok(()), |refusals| Err(PlanError::Refused(refusals)))?;
    instances.into_iter().map(|instance| instance.specs(project, host)).collect()
}
