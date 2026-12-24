use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, PortBinding};
use itertools::{Either, Itertools};
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::{Ready, Restart, Start, Stop, Supervision};
use zirbana::container::{Container, Lifetime};
use zirbana::errors::{InvalidValue, Refusal, Site, Subject, repeated};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::ports::bindings;
use zirbana_docker::projects::Owner;
use zirbana_docker::{ContainerSpec, Daemon, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, Routing, ServiceEngine, interface};
use zirbana_registry::PinnedImage;

use super::traefik::listeners;
use crate::containers::spec;
use crate::ownership::{NAMESPACE, WorkloadLabel, unit_name};
use crate::{DeploymentError, DriverError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct ServiceContainer {
    pub(crate) name: Option<&'static str> = None,
    pub(crate) command: NEVec<String>,
    pub(crate) env: BTreeMap<Generated, (&'static str, SecretString)> = BTreeMap::new(),
    pub(crate) variables: &'static [(&'static str, &'static str)] = &[],
    pub(crate) user: Option<&'static str> = None,
    pub(crate) port: NonZero<u16>,
    pub(crate) storage: Option<Mount> = None,
    pub(crate) ready: Ready<NonZero<u16>>,
    pub(crate) stop: Stop,
    pub(crate) uploads: Vec<Upload> = Vec::new(),
}

#[derive(Debug)]
pub(crate) enum Definition {
    Described(NEVec<ServiceContainer>),
    Specified(NEVec<ContainerSpec>),
}

#[derive(Debug)]
pub(crate) struct ServiceInstance<'record> {
    pub(crate) name: Name,
    pub(crate) image: PinnedImage,
    pub(crate) category: ServiceKind,
    pub(crate) engine: ServiceEngine,
    pub(crate) containers: Definition,
    pub(crate) ports: &'record BTreeMap<NonZero<u16>, NonZero<u16>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ServiceLifetime<'owner> {
    Development { owner: &'owner Owner, durable: &'owner BTreeSet<String> },
    Durable,
}

impl<'owner> ServiceLifetime<'owner> {
    pub(crate) const fn session(self) -> Option<&'owner Owner> {
        match self {
            Self::Development { owner, .. } => Some(owner),
            Self::Durable => None,
        }
    }

    fn supervision(self, container: &str) -> (Lifetime, Restart, Option<&'owner Owner>) {
        match self {
            Self::Development { durable, .. } if durable.contains(container) => (Lifetime::Stable, Restart::Always, None),
            Self::Development { owner, .. } => (Lifetime::Ephemeral, Restart::Never, Some(owner)),
            Self::Durable => (Lifetime::Stable, Restart::Always, None),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exposure {
    Proxy,
    Proxied(NonZero<u16>),
    Direct(NonZero<u16>),
}

struct Unit {
    alias: Name,
    exposure: Exposure,
    container: Either<ServiceContainer, ContainerSpec>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn specs(
    project: &Project,
    instances: Vec<ServiceInstance<'_>>,
    declared: &[Container<Supervision<Start, Restart, NonZero<u16>>>],
    daemon: &Daemon,
    lifetime: ServiceLifetime<'_>,
) -> Result<Vec<NEVec<ContainerSpec>>, DeploymentError> {
    let mut failures = Vec::new();
    let services = instances
        .into_iter()
        .map(|instance| {
            let ServiceInstance { name, image, category, engine, containers, ports } = instance;
            let (units, refused): (Vec<_>, Vec<_>) = match containers {
                Definition::Described(containers) => containers.into_iter().map(|container| unit(&name, category, ports, container)).partition_result(),
                Definition::Specified(containers) => containers.into_iter().map(|spec| specified(&name, spec)).partition_result(),
            };
            failures.extend(refused.into_iter().map(DriverError::from));
            (name, engine, image, units)
        })
        .collect::<Vec<_>>();
    let units = services.iter().flat_map(|(name, _, _, units)| units.iter().map(move |unit| (name, unit))).collect::<Vec<_>>();
    let service = |name: &Name| Site::from(Subject::Named { kind: Kind::Instance, name: name.clone() });
    let claims = iter::chain(declared.iter().map(|container| (container.id.name(), Site::from(&container.id))), units.iter().map(|(name, unit)| (&unit.alias, service(name))));
    let listening = units.iter().filter_map(|(_, unit)| match unit.exposure {
        Exposure::Proxied(port) | Exposure::Direct(port) => Some((port, service(&unit.alias))),
        Exposure::Proxy => None,
    });
    let clashes: Vec<Refusal> =
        iter::chain(repeated(claims, |alias| format!("another container is named `{alias}`")), repeated(listening, |port| format!("port {port} is recorded for more than one container"))).collect();
    failures.extend(NEVec::try_from_vec(clashes).map(|refusals| DriverError::from(PlanError::Refused(refusals))));
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Driver(failures)))?;
    let fronts = units
        .iter()
        .filter_map(|&(name, unit)| match unit.exposure {
            Exposure::Proxied(listen) => Some((name, &unit.alias, listen, unit.container.as_ref().left()?.port)),
            Exposure::Proxy | Exposure::Direct(_) => None,
        })
        .collect::<Vec<_>>();
    let (flags, upload) = listeners(fronts.iter().map(|&(_, alias, listen, upstream)| (alias, listen, upstream)))?;
    let shared = project.network().name;
    let joined = NEVec::from((shared.clone(), fronts.iter().map(|&(name, ..)| project.container_name(name)).unique().collect()));
    let published = fronts.into_iter().map(|(_, _, listen, _)| (listen, listen)).collect::<Vec<_>>();
    let made = |(instance, engine, image): (&Name, ServiceEngine, &PinnedImage), Unit { alias, exposure, container }: Unit| -> Result<ContainerSpec, DeploymentError> {
        let (lifetime, restart, owner) = lifetime.supervision(&project.container_name(instance));
        let label = || (NAMESPACE.key(WorkloadLabel::ServiceEngine), engine.to_string());
        let project = owner.map_or_else(|| project.clone(), |owner| project.clone().owned_by(owner.clone()));
        let container = match container {
            Either::Left(container) => container,
            Either::Right(ContainerSpec { body, probe, uploads, .. }) => {
                let labels = (alias == *instance).then(label).into_iter().collect();
                let row = Container { id: Id::try_from(alias).map_err(PlanError::from)?, image: (), lifetime, keep: Supervision { start: Start::Manual, restart, ready: None, .. }, on: (), .. };
                let body = ContainerCreateBody { labels: Some(labels), ..body };
                return Ok(ContainerSpec { started: true, probe, uploads, ..spec(&project, &row, body, daemon.gateway, image, &nev![shared.clone()])? });
            }
        };
        let ServiceContainer { name, mut command, env, variables, user, port, storage, ready, stop, mut uploads } = container;
        let (networks, bindings) = match exposure {
            Exposure::Proxy => {
                uploads.push(upload.clone());
                command.extend(flags.iter().cloned());
                (joined.clone(), published.clone())
            }
            Exposure::Proxied(_) => (nev![project.container_name(instance)], Vec::new()),
            Exposure::Direct(listen) => (nev![shared.clone()], vec![(port, listen)]),
        };
        let mounts = storage.map(|mut mount| {
            mount.source = (mount.typ == Some(MountType::VOLUME)).then(|| project.container_name(&alias));
            vec![mount]
        });
        let exposed = bindings.iter().map(|(inside, _)| format!("{inside}/tcp")).collect::<Vec<_>>();
        let binding = |listen: NonZero<u16>| Some(vec![PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: Some(listen.to_string()) }]);
        let port_bindings = bindings.iter().map(|&(inside, outside)| (format!("{inside}/tcp"), binding(outside))).collect::<HashMap<_, _>>();
        let secrets = env.values().map(|(variable, value)| format!("{variable}={}", value.expose_secret()));
        let base = ContainerCreateBody {
            env: Some(secrets.chain(variables.iter().map(|(variable, value)| format!("{variable}={value}"))).collect()),
            user: user.map(str::to_owned),
            exposed_ports: (!exposed.is_empty()).then_some(exposed),
            labels: Some(name.is_none().then(label).into_iter().collect()),
            host_config: Some(HostConfig { mounts, port_bindings: (!port_bindings.is_empty()).then_some(port_bindings), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let keep = Supervision { start: Start::Manual, restart, ready: Some(ready), stop, .. };
        let row = Container { id: Id::try_from(alias).map_err(PlanError::from)?, image: (), command: Some(command), lifetime, keep, port: Some(port), on: (), .. };
        Ok(ContainerSpec { started: true, uploads, ..spec(&project, &row, base, daemon.gateway, image, &networks)? })
    };
    let (assembled, errors): (Vec<_>, Vec<_>) = services
        .into_iter()
        .map(|(name, engine, image, members)| {
            let (specs, errors): (Vec<_>, Vec<_>) = members.into_iter().map(|unit| made((&name, engine, &image), unit)).partition_result();
            (NEVec::try_from_vec(specs), errors)
        })
        .unzip();
    DeploymentError::all(errors.into_iter().flatten()).map(|()| assembled.into_iter().flatten().collect())
}

pub(super) fn volume(target: &str) -> Mount { Mount { target: Some(target.to_owned()), typ: Some(MountType::VOLUME), ..Mount::default() } }

fn unit(instance: &Name, category: ServiceKind, ports: &BTreeMap<NonZero<u16>, NonZero<u16>>, container: ServiceContainer) -> Result<Unit, PlanError> {
    let alias = unit_name(instance, container.name).map_err(|invalid: InvalidValue| PlanError::Refused(NEVec::new(Refusal::from(invalid))))?;
    let listen = || ports.get(&container.port).copied().ok_or_else(|| PlanError::unpublished(&alias, &[container.port]));
    let exposure = match (category, container.name, interface(category).routing) {
        (ServiceKind::ReverseProxy, None, _) => Exposure::Proxy,
        (_, _, Routing::Proxied) => Exposure::Proxied(listen()?),
        (_, _, Routing::Direct) => Exposure::Direct(listen()?),
    };
    Ok(Unit { alias, exposure, container: Either::Left(container) })
}

fn specified(instance: &Name, spec: ContainerSpec) -> Result<Unit, PlanError> {
    let alias = spec.identity.parse::<Name>().map_err(|invalid: InvalidValue| PlanError::Refused(NEVec::new(Refusal::from(invalid))))?;
    let published = bindings(spec.body.host_config.as_ref().and_then(|host| host.port_bindings.as_ref())).find_map(|(_, _, port)| port);
    let listen = published.ok_or_else(|| PlanError::unpublished(instance, &[]))?;
    Ok(Unit { alias, exposure: Exposure::Direct(listen), container: Either::Right(spec) })
}
