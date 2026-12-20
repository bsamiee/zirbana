use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, PortBinding};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeSet, NEVec, NonEmptyIterator, nebts, nev};
use secrecy::ExposeSecret;
use zirbana_docker::container::{ImageSelector, Wanted, created};
use zirbana_docker::endpoint::Daemon;
use zirbana_docker::DockerError;
use zirbana_docker::project::{Label, Project, name, network, session_labels, unit_name};
use zirbana_document::catalog::{InstancePort, Member, Routing, Service, Upload, interface};
use zirbana_document::category::Category;
use zirbana_document::error::{Refusal, Subject};
use zirbana_document::host::paths::EngineHome;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::local::Container;
use zirbana_document::names::Name;
use zirbana_document::process::{Keep, Lifetime, Restart, Start};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Formed<'record> {
    pub instance: Name,
    pub image: ImageSelector,
    pub category: Category,
    pub member: Member,
    pub services: NEVec<Service>,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn fronts(formed: &[Formed<'_>]) -> Result<Vec<PortForward>, DockerError> {
    let proxied = formed.iter().filter(|held| matches!(interface(held.category).routing, Routing::Proxied));
    let routes = proxied.flat_map(|held| {
        held.services.iter().filter_map(|unit| {
            let listen = *held.ports.get(&unit.port)?;
            Some(unit_name(&held.instance, unit.name).map(|name| PortForward { name, listen, upstream: unit.port }))
        })
    });
    let (routes, refused): (Vec<_>, Vec<_>) = routes.partition_result();
    NEVec::try_from_vec(refused).map_or(Ok(routes), |refused| Err(DockerError::Refused(refused)))
}

pub fn parts(
    project: &Project,
    formed: Vec<Formed<'_>>,
    containers: &[Container<Keep<Start, Restart, NonZero<u16>>>],
    daemon: &Daemon,
    flags: &[String],
    fronted: &Upload,
    lifetime: PartLifetime<'_>,
) -> Result<Vec<NEVec<Wanted>>, NEVec<DockerError>> {
    let shared = network(project).name;
    let session = match project {
        Project::Fixture { label, .. } => label.to_string(),
        Project::Backend { backend: _, environment: _ } | Project::Helper | Project::Registry => project.to_string(),
    };
    let marks = lifetime.session().map(|home| session_labels(home, &session)).transpose()?;
    let declared = containers.iter().map(|container| (container.id.name(), Subject::from(&container.id))).collect::<BTreeMap<_, _>>();
    let ported = formed.into_iter().map(|Formed { instance, image, category, member, services, ports }| {
        let role = (matches!(category, Category::ReverseProxy), interface(category).routing);
        let units = services.into_nonempty_iter().map(|unit| {
            let loopback = (!role.0).then(|| ports.get(&unit.port).copied().ok_or(unit.port)).transpose();
            unit_name(&instance, unit.name).map(|alias| (alias, unit, loopback))
        });
        let units = units.collect::<NEVec<_>>();
        (instance, role, member, image, units)
    });
    let ported = ported.collect::<Vec<_>>();
    let aliased = ported.iter().flat_map(|(instance, role, _, _, units)| units.iter().map(move |unit| (instance, *role, unit)));
    let (aliased, unaliased): (Vec<_>, Vec<_>) = aliased.map(|(instance, role, unit)| unit.as_ref().map(|(alias, held, loopback)| (instance, role, alias, held, loopback))).partition_result();
    let clashed = aliased.iter().filter_map(|&(instance, _, alias, _, _)| Some((instance, declared.get(alias)?)));
    let clashed = clashed.map(|(instance, held)| Refusal::Duplicate { subject: held.clone(), by: nebts![held.clone(), Subject::Thing { kind: Kind::Instance, name: instance.clone() }] });
    let unported = aliased.iter().filter_map(|&(_, _, alias, _, loopback)| loopback.as_ref().err().map(|&port| InstancePort { instance: alias.clone(), port }));
    let fronts = aliased.iter().filter_map(|(instance, role, alias, _, loopback)| match (role, loopback) {
        ((false, Routing::Proxied), Ok(Some(held))) => Some((*instance, *alias, *held)),
        ((false, Routing::Proxied), Ok(None) | Err(_)) | ((false, Routing::Direct) | (true, Routing::Direct | Routing::Proxied), _) => None,
    });
    let fronts = fronts.collect::<Vec<_>>();
    let doubled = fronts.iter().into_group_map_by(|(_, _, listen)| *listen).into_iter().filter_map(|(port, sharing)| {
        let by = sharing.into_iter().map(|(_, front, _)| Subject::Thing { kind: Kind::Instance, name: (*front).clone() }).collect::<BTreeSet<_>>();
        Some(Refusal::Duplicate { subject: Subject::Port(port), by: NEBTreeSet::try_from_set(by).filter(|by| by.len().get() > 1)? })
    });
    let refused = unaliased.into_iter().cloned().chain(clashed).chain(doubled).collect::<Vec<_>>();
    let failed = iter::chain(NEVec::try_from_vec(refused).map(DockerError::Refused), NEVec::try_from_vec(unported.collect()).map(|ports| DockerError::Unported { ports }));
    NEVec::try_from_vec(failed.collect()).map_or(Ok(()), Err)?;
    let joined = NEVec::from((shared.clone(), fronts.iter().map(|(instance, _, _)| name(project, instance)).unique().collect()));
    let published = fronts.iter().map(|&(_, _, held)| (held, held)).collect::<Vec<_>>();
    let made = |instance: &Name,
                role: (bool, Routing),
                member: Member,
                image: &ImageSelector,
                (alias, unit, loopback): (Name, Service, Result<Option<NonZero<u16>>, NonZero<u16>>)|
     -> Result<Wanted, DockerError> {
        let (lifetime, restart, marks) = match lifetime {
            PartLifetime::Development { durable, .. } if durable.contains(&name(project, instance)) => (Lifetime::Stable, Restart::Always, None),
            PartLifetime::Session(_) | PartLifetime::Development { .. } => (Lifetime::Ephemeral, Restart::Never, marks.as_ref()),
            PartLifetime::Durable => (Lifetime::Stable, Restart::Always, None),
        };
        let Service { name: suffix, mut command, env, variables, user, port, volume, ready, stop, mut uploads } = unit;
        let held = loopback.map_err(|unheld| DockerError::Unported { ports: nev![InstancePort { instance: alias.clone(), port: unheld }] })?;
        let (networks, bindings) = match role {
            (true, Routing::Direct | Routing::Proxied) => {
                uploads.push(fronted.clone());
                command.extend(flags.iter().cloned());
                (joined.clone(), published.clone())
            }
            (false, Routing::Proxied) => (nev![name(project, instance)], Vec::new()),
            (false, Routing::Direct) => (nev![shared.clone()], held.map(|bound| (port, bound)).into_iter().collect()),
        };
        let container = name(project, &alias);
        let mounts = volume.map(|target| vec![Mount { target: Some(target.to_owned()), source: Some(container), typ: Some(MountType::VOLUME), ..Mount::default() }]);
        let exposed = bindings.iter().map(|(inside, _)| format!("{inside}/tcp")).collect::<Vec<_>>();
        let binding = |host_port: NonZero<u16>| Some(vec![PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: Some(host_port.to_string()) }]);
        let port_bindings = bindings.iter().map(|(inside, outside)| (format!("{inside}/tcp"), binding(*outside))).collect::<HashMap<_, _>>();
        let primary = suffix.is_none().then(|| (Label::Member.to_string(), member.to_string()));
        let labels = marks.into_iter().flatten().map(|(key, value)| (key.clone(), value.clone())).chain(primary);
        let stated = env.values().map(|(variable, value)| format!("{variable}={}", value.expose_secret()));
        let base = ContainerCreateBody {
            env: Some(stated.chain(variables.iter().map(|(variable, value)| format!("{variable}={value}"))).collect()),
            user: user.map(str::to_owned),
            exposed_ports: (!exposed.is_empty()).then_some(exposed),
            labels: Some(labels.collect()),
            host_config: Some(HostConfig { mounts, port_bindings: (!port_bindings.is_empty()).then_some(port_bindings), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let keep = Keep { start: Start::Manual, restart, ready: Some(ready), stop, .. };
        let id = Id::try_from(alias).map_err(|refusal| DockerError::Refused(nev![refusal]))?;
        let row = Container { id, image: (), command: Some(command), lifetime, keep, port: Some(port), on: (), .. };
        Wanted { started: true, ..created(project, &row, base, daemon.gateway, image, None, &networks)? }.with_uploads(uploads)
    };
    let machines = ported.into_iter().map(|(instance, role, member, image, units)| {
        let units = units.into_nonempty_iter().map(|unit| unit.map_err(|refusal| DockerError::Refused(nev![refusal])).and_then(|unit| made(&instance, role, member, &image, unit)));
        units.collect::<Result<NEVec<_>, _>>().map_err(NEVec::new)
    });
    machines.collect()
}
