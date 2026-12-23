use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, PortBinding};
use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec, nev};
use secrecy::ExposeSecret;
use zirbana::app::process::{Restart, Start, Supervision};
use zirbana::container::{Container, Lifetime};
use zirbana::errors::{Refusal, Subject, grouped};
use zirbana::host::paths::EngineHome;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana::service::ServiceKind;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::{ContainerSpec, Daemon, ImageReference, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{InstancePort, Member, Routing, interface};

use crate::containers::spec;
use crate::ownership::{NAMESPACE, WorkloadLabel, session, unit_name};
use crate::services::definitions::ServiceDefinition;
use crate::{DeploymentError, DriverError};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Formed<'record> {
    pub instance: Name,
    pub image: ImageReference,
    pub category: ServiceKind,
    pub member: Member,
    pub services: NEVec<ServiceDefinition>,
    pub ports: &'record BTreeMap<NonZero<u16>, NonZero<u16>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortForward {
    pub name: Name,
    pub listen: NonZero<u16>,
    pub upstream: NonZero<u16>,
}

#[derive(Debug, Clone, Copy)]
pub enum PartLifetime<'home> {
    Session(EngineHome<'home>),
    Development { home: EngineHome<'home>, durable: &'home BTreeSet<String> },
    Durable,
}

impl<'home> PartLifetime<'home> {
    #[must_use]
    pub const fn session(self) -> Option<EngineHome<'home>> {
        match self {
            Self::Session(home) | Self::Development { home, .. } => Some(home),
            Self::Durable => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Proxy,
    Proxied,
    Direct,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn fronts(formed: &[Formed<'_>]) -> Result<Vec<PortForward>, PlanError> {
    let proxied = formed.iter().filter(|held| matches!(interface(held.category).routing, Routing::Proxied));
    let routes = proxied.flat_map(|held| {
        held.services.iter().filter_map(|unit| {
            let listen = *held.ports.get(&unit.port)?;
            Some(unit_name(&held.instance, unit.name).map(|name| PortForward { name, listen, upstream: unit.port }))
        })
    });
    let (routes, refused): (Vec<_>, Vec<_>) = routes.partition_result();
    NEVec::try_from_vec(refused).map_or(Ok(routes), |refused| Err(PlanError::Refused(refused)))
}

pub fn parts(
    project: &Project,
    formed: Vec<Formed<'_>>,
    containers: &[Container<Supervision<Start, Restart, NonZero<u16>>>],
    daemon: &Daemon,
    flags: &[String],
    fronted: &Upload,
    lifetime: PartLifetime<'_>,
) -> Result<Vec<NEVec<ContainerSpec>>, DeploymentError> {
    let shared = project.network().name;
    let declared = containers.iter().map(|container| (container.id.name(), Subject::from(&container.id))).collect::<BTreeMap<_, _>>();
    let (machines, unaliased): (Vec<_>, Vec<_>) = formed
        .into_iter()
        .map(|Formed { instance, image, category, member, services, ports }| {
            let routing = interface(category).routing;
            let is_proxy = matches!(category, ServiceKind::ReverseProxy);
            let (units, refused): (Vec<_>, Vec<_>) = services
                .into_iter()
                .map(|unit| {
                    let alias = unit_name(&instance, unit.name)?;
                    let role = match (is_proxy, unit.name, routing) {
                        (true, None, _) => Role::Proxy,
                        (_, _, Routing::Proxied) => Role::Proxied,
                        (_, _, Routing::Direct) => Role::Direct,
                    };
                    let loopback = (role != Role::Proxy).then(|| ports.get(&unit.port).copied().ok_or(unit.port)).transpose();
                    Ok::<_, Refusal>((alias, role, unit, loopback))
                })
                .partition_result();
            (NEVec::try_from_vec(units).map(|units| (instance, member, image, units)), refused)
        })
        .unzip();
    let machines = machines.into_iter().flatten().collect::<Vec<_>>();
    let aliased = machines.iter().flat_map(|(instance, _, _, units)| units.iter().map(move |(alias, role, _, loopback)| (instance, alias, *role, loopback))).collect::<Vec<_>>();
    let clashed = grouped::<_, _, Vec<_>>(aliased.iter().map(|&(instance, alias, _, _)| (alias, [instance]))).into_iter().filter_map(|(alias, instances)| {
        let held = declared.get(alias);
        let owners = (held.is_some() || instances.len() > 1)
            .then(|| held.cloned().into_iter().chain(instances.into_iter().map(|instance| Subject::Thing { kind: Kind::Instance, name: instance.clone() })).collect::<BTreeSet<_>>())?;
        Some(Refusal::Duplicate { subject: Subject::Thing { kind: Kind::Container, name: alias.clone() }, by: NEBTreeSet::try_from_set(owners)? })
    });
    let unported = aliased.iter().filter_map(|&(_, alias, _, loopback)| loopback.as_ref().err().map(|&port| InstancePort { instance: alias.clone(), port })).collect::<Vec<_>>();
    let doubled = grouped::<_, _, Vec<_>>(aliased.iter().filter_map(|&(_, alias, role, loopback)| match (role, loopback) {
        (Role::Proxied | Role::Direct, Ok(Some(listen))) => Some((*listen, [alias])),
        (Role::Proxy, _) | (Role::Proxied | Role::Direct, Ok(None) | Err(_)) => None,
    }))
    .into_iter()
    .filter_map(|(port, sharing)| {
        let by = sharing.into_iter().map(|front| Subject::Thing { kind: Kind::Instance, name: front.clone() }).collect::<BTreeSet<_>>();
        Some(Refusal::Duplicate { subject: Subject::Port(port), by: NEBTreeSet::try_from_set(by).filter(|by| by.len().get() > 1)? })
    });
    let refused = unaliased.into_iter().flatten().chain(clashed).chain(doubled).collect::<Vec<_>>();
    let failed = iter::chain(NEVec::try_from_vec(refused).map(PlanError::Refused), NEVec::try_from_vec(unported).map(|ports| PlanError::Unported { ports }));
    NEVec::try_from_vec(failed.map(DriverError::from).collect()).map_or(Ok(()), |failures| Err(DeploymentError::Driver(failures)))?;
    let fronts = aliased
        .into_iter()
        .filter_map(|(instance, _, role, loopback)| match (role, loopback) {
            (Role::Proxied, Ok(Some(held))) => Some((instance, *held)),
            (Role::Proxy | Role::Direct, _) | (Role::Proxied, Ok(None) | Err(_)) => None,
        })
        .collect::<Vec<_>>();
    let joined = NEVec::from((shared.clone(), fronts.iter().map(|(instance, _)| project.container_name(instance)).unique().collect()));
    let published = fronts.into_iter().map(|(_, held)| (held, held)).collect::<Vec<_>>();
    let owner = lifetime
        .session()
        .filter(|_| match lifetime {
            PartLifetime::Session(_) => !machines.is_empty(),
            PartLifetime::Development { durable, .. } => machines.iter().any(|(instance, ..)| !durable.contains(&project.container_name(instance))),
            PartLifetime::Durable => false,
        })
        .map(|home| project.owner.clone().map_or_else(|| session(home, &project.name), Ok))
        .transpose()?;
    let made = |instance: &Name,
                member: Member,
                image: &ImageReference,
                (alias, role, unit, loopback): (Name, Role, ServiceDefinition, Result<Option<NonZero<u16>>, NonZero<u16>>)|
     -> Result<ContainerSpec, DeploymentError> {
        let (lifetime, restart, owner) = match lifetime {
            PartLifetime::Development { durable, .. } if durable.contains(&project.container_name(instance)) => (Lifetime::Stable, Restart::Always, None),
            PartLifetime::Session(_) | PartLifetime::Development { .. } => (Lifetime::Ephemeral, Restart::Never, owner.as_ref()),
            PartLifetime::Durable => (Lifetime::Stable, Restart::Always, None),
        };
        let ServiceDefinition { name: suffix, mut command, env, variables, user, port, volume, ready, stop, mut uploads } = unit;
        let held = loopback.map_err(|unheld| PlanError::Unported { ports: nev![InstancePort { instance: alias.clone(), port: unheld }] })?;
        let (networks, bindings) = match role {
            Role::Proxy => {
                uploads.push(fronted.clone());
                command.extend(flags.iter().cloned());
                (joined.clone(), published.clone())
            }
            Role::Proxied => (nev![project.container_name(instance)], Vec::new()),
            Role::Direct => (nev![shared.clone()], held.map(|bound| (port, bound)).into_iter().collect()),
        };
        let container = project.container_name(&alias);
        let mounts = volume.map(|target| vec![Mount { target: Some(target.to_owned()), source: Some(container), typ: Some(MountType::VOLUME), ..Mount::default() }]);
        let exposed = bindings.iter().map(|(inside, _)| format!("{inside}/tcp")).collect::<Vec<_>>();
        let binding = |host_port: NonZero<u16>| Some(vec![PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: Some(host_port.to_string()) }]);
        let port_bindings = bindings.iter().map(|(inside, outside)| (format!("{inside}/tcp"), binding(*outside))).collect::<HashMap<_, _>>();
        let primary = suffix.is_none().then(|| (NAMESPACE.key(WorkloadLabel::Member), member.to_string()));
        let stated = env.values().map(|(variable, value)| format!("{variable}={}", value.expose_secret()));
        let base = ContainerCreateBody {
            env: Some(stated.chain(variables.iter().map(|(variable, value)| format!("{variable}={value}"))).collect()),
            user: user.map(str::to_owned),
            exposed_ports: (!exposed.is_empty()).then_some(exposed),
            labels: Some(primary.into_iter().collect()),
            host_config: Some(HostConfig { mounts, port_bindings: (!port_bindings.is_empty()).then_some(port_bindings), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let keep = Supervision { start: Start::Manual, restart, ready: Some(ready), stop, .. };
        let id = Id::try_from(alias).map_err(|refusal| PlanError::Refused(nev![refusal]))?;
        let row = Container { id, image: (), command: Some(command), lifetime, keep, port: Some(port), on: (), .. };
        let project = owner.map_or_else(|| project.clone(), |owner| project.clone().owned_by(owner.clone()));
        Ok(ContainerSpec { started: true, uploads, ..spec(&project, &row, base, daemon.gateway, image, &networks)? })
    };
    let (assembled, errors): (Vec<_>, Vec<_>) = machines
        .into_iter()
        .map(|(instance, member, image, units)| {
            let (wanted, faults): (Vec<_>, Vec<_>) = units.into_iter().map(|unit| made(&instance, member, &image, unit)).partition_result();
            (NEVec::try_from_vec(wanted), faults)
        })
        .unzip();
    NEVec::try_from_vec(errors.into_iter().flatten().collect()).map_or_else(|| Ok(assembled.into_iter().flatten().collect()), |failures| Err(DeploymentError::observations(failures)))
}
