use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, PortBinding};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::{Ready, Restart, Start, Supervision};
use zirbana::container::{Container, Lifetime};
use zirbana::errors::{Site, repeated};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::reference::{Id, Segment};
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::ports::bindings;
use zirbana_docker::projects::Owner;
use zirbana_docker::{ContainerSpec, Gateway, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Routing, ServiceEngine, interface};
use zirbana_registry::PinnedImage;

use super::traefik::listeners;
use crate::DeploymentError;
use crate::containers::spec;
use crate::ownership::{NAMESPACE, WorkloadLabel};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct ServiceContainer {
    pub(super) command: NEVec<String>,
    pub(super) env: Vec<(&'static str, SecretString)> = Vec::new(),
    pub(super) uploads: Vec<Upload> = Vec::new(),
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
    pub(super) name: Name,
    pub(super) image: PinnedImage,
    pub(super) category: ServiceKind,
    pub(super) engine: ServiceEngine,
    pub(super) volume: Option<&'static str>,
    pub(super) containers: Definition,
    pub(super) ports: &'record BTreeMap<NonZero<u16>, NonZero<u16>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ServiceLifetime<'owner> {
    Session { owner: &'owner Owner, durable: &'owner BTreeSet<String> },
    Durable,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceInstance<'_> {
    fn is_proxied(&self) -> bool { interface(self.category).routing == Routing::Proxied }

    fn published(&self) -> Result<Vec<(String, Option<NonZero<u16>>)>, PlanError> {
        match &self.containers {
            Definition::Described(_) if self.category == ServiceKind::ReverseProxy => Ok(vec![(self.name.to_string(), None)]),
            Definition::Described(container) => {
                let listen = self.ports.get(&container.port).ok_or_else(|| PlanError::unpublished(&self.name, &[container.port]))?;
                Ok(vec![(self.name.to_string(), Some(*listen))])
            }
            Definition::Specified(specs) => {
                let listening = |spec: &ContainerSpec| bindings(spec.body.host_config.as_ref()?.port_bindings.as_ref()).find_map(|(_, _, port)| port);
                specs.iter().map(|spec| Ok((spec.identity.clone(), Some(listening(spec).ok_or_else(|| PlanError::unpublished(&self.name, &[]))?)))).collect()
            }
        }
    }

    fn front(&self) -> Result<Option<(Name, NonZero<u16>, NonZero<u16>)>, PlanError> {
        let Definition::Described(container) = &self.containers else { return Ok(None) };
        let listening = self.is_proxied().then(|| self.published()).transpose()?.into_iter().flatten().find_map(|(_, listen)| listen);
        Ok(listening.map(|listen| (self.name.clone(), listen, container.port)))
    }
}

pub(super) fn specs(
    project: &Project,
    instances: Vec<ServiceInstance<'_>>,
    declared: &[Container<Supervision<Start, Restart, NonZero<u16>>>],
    gateway: Gateway,
    lifetime: ServiceLifetime<'_>,
) -> Result<Vec<NEVec<ContainerSpec>>, DeploymentError> {
    let published = instances.iter().map(|instance| Ok((Site::from(Segment::Instance(instance.name.clone())), instance.published()?))).collect::<Result<Vec<_>, PlanError>>()?;
    let units = published.iter().flat_map(|(site, units)| units.iter().map(move |unit| (site, unit)));
    let named = declared.iter().map(|container| (container.id.name().to_string(), Site::from(&container.id))).chain(units.clone().map(|(site, (alias, _))| (alias.clone(), site.clone())));
    let listening = units.filter_map(|(site, (_, port))| Some(((*port)?, site.clone())));
    let clashes = iter::chain(repeated(named, |alias| format!("another container is named `{alias}`")), repeated(listening, |port| format!("port {port} is recorded for more than one container")));
    NEVec::try_from_vec(clashes.collect()).map_or(Ok(()), |refusals| Err(PlanError::Refused(refusals)))?;

    let fronts = instances.iter().map(ServiceInstance::front).filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
    let (flags, upload) = listeners(fronts.iter().map(|(name, listen, upstream)| (name, *listen, *upstream)))?;
    let shared = project.network().name;
    let assembled = instances.into_iter().map(|instance| {
        let is_proxied = instance.is_proxied();
        let ServiceInstance { name, image, category, engine, volume, containers, ports } = instance;
        let unit = project.container_name(&name);
        let (kept, restart, owned) = match lifetime {
            ServiceLifetime::Session { owner, durable } if !durable.contains(&unit) => (Lifetime::Ephemeral, Restart::Never, project.clone().owned_by(owner.clone())),
            ServiceLifetime::Session { .. } | ServiceLifetime::Durable => (Lifetime::Stable, Restart::Always, project.clone()),
        };
        let label = (NAMESPACE.key(WorkloadLabel::ServiceEngine), engine.to_string());
        let made = |alias: Name, ready, command, body, networks: &NEVec<String>| {
            let row = Container { id: Id::try_from(alias)?, image: (), command, lifetime: kept, keep: Supervision { start: Start::Manual, restart, ready, .. }, on: (), .. };
            Ok::<_, DeploymentError>(ContainerSpec { started: true, ..spec(&owned, &row, body, gateway, &image, networks)? })
        };
        let container = match containers {
            Definition::Described(container) => *container,
            Definition::Specified(specs) => {
                let labelled = specs.into_iter().map(|ContainerSpec { identity, body, probe, uploads, .. }| {
                    let labels = Some((identity == name.as_ref()).then(|| label.clone()).into_iter().collect());
                    Ok(ContainerSpec { probe, uploads, ..made(identity.parse()?, None, None, ContainerCreateBody { labels, ..body }, &nev![shared.clone()])? })
                });
                return labelled.collect::<Result<Vec<_>, DeploymentError>>();
            }
        };
        let ServiceContainer { command, env, uploads, port, ready } = container;
        let is_proxy = category == ServiceKind::ReverseProxy;
        let networks = match (is_proxy, is_proxied) {
            (true, _) => NEVec::from((shared.clone(), fronts.iter().map(|(front, ..)| project.container_name(front)).unique().collect())),
            (false, true) => nev![unit.clone()],
            (false, false) => nev![shared.clone()],
        };
        let direct = ports.get(&port).filter(|_| !is_proxy && !is_proxied).map(|&listen| (port, listen));
        let bound = direct.into_iter().chain(fronts.iter().filter(|_| is_proxy).map(|&(_, listen, _)| (listen, listen)));
        let binding = |listen: NonZero<u16>| Some(vec![PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: Some(listen.to_string()) }]);
        let bindings = bound.map(|(inside, listen)| (format!("{inside}/tcp"), binding(listen))).collect::<HashMap<_, _>>();
        let mount = volume.map(|target| vec![Mount { target: Some(target.to_owned()), typ: Some(MountType::VOLUME), source: Some(unit), ..Mount::default() }]);
        let body = ContainerCreateBody {
            env: Some(env.iter().map(|(variable, value)| format!("{variable}={}", value.expose_secret())).collect()),
            exposed_ports: (!bindings.is_empty()).then(|| bindings.keys().cloned().sorted().collect()),
            labels: Some(HashMap::from([label])),
            host_config: Some(HostConfig { mounts: mount, port_bindings: (!bindings.is_empty()).then_some(bindings), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let command = command.into_iter().chain(flags.iter().filter(|_| is_proxy).cloned()).collect::<Vec<_>>();
        let uploads = uploads.into_iter().chain(is_proxy.then(|| upload.clone())).collect();
        Ok(vec![ContainerSpec { uploads, ..made(name, Some(ready), NEVec::try_from_vec(command), body, &networks)? }])
    });
    assembled.filter_map_ok(NEVec::try_from_vec).collect()
}
