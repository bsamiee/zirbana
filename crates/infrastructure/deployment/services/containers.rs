use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeSet;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, RestartPolicy, RestartPolicyNameEnum};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator, nev};
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::{Lifecycle, Ready};
use zirbana::container::Container;
use zirbana::errors::{Site, repeated};
use zirbana::hosting::ServiceKind;
use zirbana::reference::{Id, Segment};
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::ports::{PublishedPort, publish, requested};
use zirbana_docker::projects::Owner;
use zirbana_docker::{ContainerSpec, DockerError, Gateway, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Routing, ServiceEngine, interface};
use zirbana_postgres::docker::Storage;
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::{Logs, Stop};

use super::traefik::{Front, Overwrites, listeners};
use crate::DeploymentError;
use crate::containers::spec;
use crate::host::ownership::{Component, NAMESPACE, ServiceRole, WorkloadLabel};
use crate::state::record::InstanceRecord;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct ServiceContainer {
    pub(super) command: NEVec<String>,
    pub(super) env: Vec<(String, SecretString)> = Vec::new(),
    pub(super) uploads: Vec<Upload> = Vec::new(),
    pub(super) volume: Option<&'static str> = None,
    pub(super) port: NonZero<u16>,
    pub(super) ready: Ready<NonZero<u16>>,
}

#[derive(Debug)]
pub(crate) enum Definition {
    Described(Box<ServiceContainer>),
    Specified(NEVec<ContainerSpec>),
}

#[derive(Debug)]
pub(crate) struct ServiceInstance<'record> {
    pub(super) stored: InstanceRecord<'record>,
    pub(super) image: PinnedImage,
    pub(super) category: ServiceKind,
    pub(super) engine: ServiceEngine,
    pub(super) containers: Definition,
    pub(super) overwrites: Overwrites,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ServiceLifetime<'owner> {
    Session { owner: &'owner Owner, durable: &'owner BTreeSet<String> },
    Durable,
    Disposable { owner: &'owner Owner },
    Restartable { owner: &'owner Owner },
}

struct Hosting {
    project: Project,
    auto_remove: Option<bool> = None,
    restart_policy: Option<RestartPolicy> = None,
    volume: Option<String> = None,
}

impl ServiceLifetime<'_> {
    pub(super) const fn storage(self) -> Storage {
        match self {
            Self::Session { .. } | Self::Durable => Storage::Durable,
            Self::Disposable { .. } => Storage::Memory,
            Self::Restartable { .. } => Storage::Unsynced,
        }
    }

    const fn stop_timeout(self, role: ServiceRole) -> Option<i64> {
        match (self, role) {
            (Self::Disposable { .. }, _) | (Self::Restartable { .. }, ServiceRole::Pooler) => Some(1),
            (Self::Restartable { .. }, ServiceRole::Server) | (Self::Session { .. } | Self::Durable, _) => None,
        }
    }

    fn hosting(self, project: &Project, category: ServiceKind, unit: &str) -> Hosting {
        let owned = |owner: &Owner| project.clone().owned_by(owner.clone());
        let volume = interface(category).keeps_data.then(|| unit.to_owned());
        match self {
            Self::Session { owner, durable } if !durable.contains(unit) => Hosting { project: owned(owner), auto_remove: Some(true), volume, .. },
            Self::Session { .. } | Self::Durable => Hosting { project: project.clone(), volume, .. },
            Self::Disposable { owner } => Hosting { project: owned(owner), auto_remove: Some(true), .. },
            Self::Restartable { owner } => Hosting { project: owned(owner), restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() }), .. },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'record> ServiceInstance<'record> {
    fn is_proxied(&self) -> bool { interface(self.category).routing == Routing::Proxied }

    fn listen(&self, port: NonZero<u16>) -> Result<NonZero<u16>, PlanError> { self.stored.instance.ports.get(&port).copied().ok_or_else(|| PlanError::unpublished(self.stored.name, &[port])) }

    fn published(&self) -> Result<Vec<(&str, Option<NonZero<u16>>)>, PlanError> {
        match &self.containers {
            Definition::Described(_) if self.category == ServiceKind::ReverseProxy => Ok(vec![(self.stored.name.as_ref(), None)]),
            Definition::Described(container) => Ok(vec![(self.stored.name.as_ref(), Some(self.listen(container.port)?))]),
            Definition::Specified(specs) => {
                let listening = |spec: &ContainerSpec| requested(spec.body.host_config.as_ref()).find_map(|published| published.port);
                specs.iter().map(|spec| Ok((spec.identity.as_str(), Some(listening(spec).ok_or_else(|| PlanError::unpublished(self.stored.name, &[]))?)))).collect()
            }
        }
    }

    fn front(&self) -> Result<Option<Front<'record>>, PlanError> {
        match &self.containers {
            Definition::Described(container) if self.is_proxied() =>
                Ok(Some(Front { name: self.stored.name, listen: self.listen(container.port)?, upstream: container.port, overwrites: self.overwrites })),
            Definition::Described(_) | Definition::Specified(_) => Ok(None),
        }
    }
}

pub(crate) fn specs(
    project: &Project,
    instances: Vec<ServiceInstance<'_>>,
    declared: &[Container<Lifecycle<NonZero<u16>>>],
    gateway: Gateway,
    lifetime: ServiceLifetime<'_>,
) -> Result<Vec<NEVec<ContainerSpec>>, DeploymentError> {
    let published = instances.iter().map(|instance| Ok((Site::from(Segment::Instance(instance.stored.name.clone())), instance.published()?))).collect::<Result<Vec<_>, PlanError>>()?;
    let units = published.iter().flat_map(|(site, units)| units.iter().map(move |unit| (site, unit)));
    let named = declared.iter().map(|container| (container.id.name().as_ref(), Site::from(&container.id))).chain(units.clone().map(|(site, (alias, _))| (*alias, site.clone())));
    let listening = units.filter_map(|(site, (_, port))| Some(((*port)?, site.clone())));
    let clashes = iter::chain(repeated(named, |alias| format!("another container is named `{alias}`")), repeated(listening, |port| format!("port {port} is recorded for more than one container")));
    NEVec::try_from_vec(clashes.collect()).map_or(Ok(()), |refusals| Err(PlanError::Refused(refusals)))?;

    let fronts = instances.iter().map(ServiceInstance::front).filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
    let (flags, upload) = listeners(fronts.iter().copied())?;
    let shared = project.network().name;
    let assembled = instances.into_iter().map(|instance| {
        let is_proxied = instance.is_proxied();
        let ServiceInstance { stored: InstanceRecord { name, instance }, image, category, engine, containers, .. } = instance;
        let unit = project.container_name(name);
        let Hosting { project: owned, auto_remove, restart_policy, volume: data } = lifetime.hosting(project, category, &unit);
        let made = |role: ServiceRole, ready, command, body: ContainerCreateBody, networks: &NEVec<String>| {
            let is_server = role == ServiceRole::Server;
            let row = Container {
                id: Id::parse_name(&role.alias(name))?,
                image: (),
                command,
                keep: Lifecycle { ready, stop: Stop::default(), .. },
                logs: Logs::default(),
                on: (),
                memory: instance.memory.filter(|_| is_server),
                cpus: instance.cpus.filter(|_| is_server),
                ..
            };
            let host = body.host_config.unwrap_or_default();
            let placed = instance.volume.as_ref().filter(|_| is_server);
            let mounts = host.mounts.map(|mounts| {
                mounts
                    .into_iter()
                    .map(|mount| match placed {
                        Some(source) if mount.typ == Some(MountType::VOLUME) => Mount { source: Some(source.clone()), ..mount },
                        _ => mount,
                    })
                    .collect()
            });
            let host_config = Some(HostConfig { auto_remove, restart_policy: restart_policy.clone(), mounts, ..host });
            let labels = Some(is_server.then(|| (NAMESPACE.key(WorkloadLabel::ServiceEngine), engine.to_string())).into_iter().collect());
            let component = Component::Service { instance: name.clone(), role };
            let stop_timeout = lifetime.stop_timeout(role).or(body.stop_timeout);
            let made = spec(&owned, &component, &row, ContainerCreateBody { labels, host_config, stop_timeout, ..body }, gateway, &image, networks)?;
            Ok::<_, DeploymentError>(ContainerSpec { existing_volumes: placed.into_iter().cloned().collect(), ..made })
        };
        let container = match containers {
            Definition::Described(container) => *container,
            Definition::Specified(specs) => {
                let placed = specs.into_nonempty_iter().map(|ContainerSpec { identity, body, probe, uploads, .. }| {
                    let role = ServiceRole::of(engine).iter().find(|role| role.alias(name) == identity);
                    let role = role.ok_or_else(|| DockerError::Missing { subject: format!("role of {identity} in {name}") })?;
                    Ok(ContainerSpec { probe, uploads, ..made(*role, None, None, body, &nev![shared.clone()])? })
                });
                return placed.collect::<Result<NEVec<_>, DeploymentError>>();
            }
        };
        let ServiceContainer { command, env, uploads, volume, port, ready } = container;
        let is_proxy = category == ServiceKind::ReverseProxy;
        let networks = match (is_proxy, is_proxied) {
            (true, _) => NEVec::from((shared.clone(), fronts.iter().map(|front| project.container_name(front.name)).unique().collect())),
            (false, true) => nev![unit],
            (false, false) => nev![shared.clone()],
        };
        let direct = instance.ports.get(&port).filter(|_| !is_proxy && !is_proxied).map(|&listen| (port, listen));
        let bound = direct.into_iter().chain(fronts.iter().filter(|_| is_proxy).map(|front| (front.listen, front.listen)));
        let bindings = publish(bound.map(|(inside, listen)| PublishedPort::tcp(inside, Ipv4Addr::LOCALHOST.into(), Some(listen))));
        let mount = volume.map(|target| vec![Mount { target: Some(target.to_owned()), typ: Some(MountType::VOLUME), source: data, ..Mount::default() }]);
        let body = ContainerCreateBody {
            env: Some(env.iter().map(|(variable, value)| format!("{variable}={}", value.expose_secret())).collect()),
            exposed_ports: (!bindings.is_empty()).then(|| bindings.keys().cloned().sorted().collect()),
            host_config: Some(HostConfig { mounts: mount, port_bindings: (!bindings.is_empty()).then_some(bindings), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let command = command.into_nonempty_iter().chain(flags.iter().filter(|_| is_proxy).cloned()).collect();
        let uploads = uploads.into_iter().chain(is_proxy.then(|| upload.clone())).collect();
        Ok(nev![ContainerSpec { uploads, ..made(ServiceRole::Server, Some(ready), Some(command), body, &networks)? }])
    });
    assembled.collect()
}
