use core::net::SocketAddr;
use core::{fmt, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::{Deserialize, Serialize};
use zirbana::app::process::Ready;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Segment};
use zirbana_accounts::Identity;
use zirbana_docker::networks::SharedNetwork;
use zirbana_docker::{Docker, Project};
use zirbana_machine::firewall::Policy;
use zirbana_placement::connection::Access;
use zirbana_placement::network::private_address;
use zirbana_placement::placement::Placement;
use zirbana_placement::reach::{Endpoint, Gap, Host, Interface, NetworkIdentity, Path, Reader};
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ServicePlacement};
use zirbana_ssh::Client;

use super::{Consumer, Grants, Permit};
use crate::DeploymentError;
use crate::changes::machine_address;
use crate::host::ownership;
use crate::machines::configuration::FIREWALL;
use crate::network::connectivity::{ConsumerPaths, PathError, answering};
use crate::plan::inventory::{Inventory, demand, ssh};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Server {
    pub name: Name,
    pub host: Host,
    pub endpoints: Vec<Endpoint>,
}

#[derive(Debug, Clone)]
pub(crate) struct Reached<'contract> {
    pub sockets: &'contract [(url::Host<String>, NonZero<u16>)],
    pub network: Option<SharedNetwork>,
    is_private: bool,
}

impl Reached<'_> {
    fn dialed(&self) -> Vec<SocketAddr> {
        let addresses = self.sockets.iter().filter(|_| self.is_private).filter_map(|(host, port)| match host {
            url::Host::Ipv4(address) => Some(SocketAddr::new((*address).into(), port.get())),
            url::Host::Ipv6(address) => Some(SocketAddr::new((*address).into(), port.get())),
            url::Host::Domain(_) => None,
        });
        addresses.collect()
    }
}

impl fmt::Display for Reached<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let place = match (&self.network, self.is_private) {
            (Some(_), _) => " on the same machine",
            (None, true) => " over a private network",
            (None, false) => "",
        };
        write!(out, "{}{place}", self.sockets.iter().format_with(" and ", |(host, port), write| write(&format_args!("{host}:{port}"))))
    }
}

#[derive(Debug, Clone, thiserror::Error)]
pub(crate) enum Unreached {
    #[error("machine:{server} of `{producer}` does not admit machine:{machine} yet. Run `zirbana apply {}` in `{}`", .producer.environment.name(), .producer.backend)]
    Closed { producer: EnvironmentAddress, server: Name, machine: Name },
    #[error(
        "no network connects machine:{machine} ({near}) with machine:{server} of `{producer}` ({far}). Peer two of their networks, join both machines to one mesh, or run this app on that machine"
    )]
    Apart { producer: EnvironmentAddress, server: Name, machine: Name, near: String, far: String },
}

impl Server {
    pub(crate) fn reached(&self, (producer, consumer): (&EnvironmentAddress, &EnvironmentAddress), (machine, from): (&Name, &Host), reader: Reader) -> Result<NEVec<Reached<'_>>, Box<Unreached>> {
        let shared = |path: &Path| match path {
            Path::Bridge { .. } => {
                let [owner, peer] = [producer, consumer].map(|side| ownership::project(&side.backend, side.environment.name()).name);
                Some(SharedNetwork { owner, peer })
            }
            Path::Loopback | Path::Private { .. } => None,
        };
        let endpoints = self.host.reached(&self.endpoints, (consumer, from), reader).map_err(|gap| {
            let (producer, server, machine) = (producer.clone(), self.name.clone(), machine.clone());
            Box::new(match gap {
                Gap::Closed => Unreached::Closed { producer, server, machine },
                Gap::Apart => Unreached::Apart { producer, server, machine, near: described(from), far: described(&self.host) },
            })
        })?;
        Ok(endpoints.into_nonempty_iter().map(|Endpoint { path, sockets }| Reached { sockets, network: shared(path), is_private: matches!(path, Path::Private { .. }) }).collect())
    }
}

// --- [OFFERS]

pub(crate) struct Servers<'run> {
    pub project: &'run Project,
    pub placement: &'run Placement,
    pub state: &'run Snapshot,
    pub hosts: &'run BTreeMap<Name, Host>,
    pub paths: &'run BTreeMap<Name, ConsumerPaths>,
}

impl Servers<'_> {
    pub(crate) fn of(&self, object: &Address) -> Result<Option<Server>, DeploymentError> {
        let home = self.state.services.home(object).map(|(name, _)| name);
        let holds = |instance: &&Instance<InstancePlacement>| home.map_or_else(|| instance.shares.iter().any(|share| share.owner == *object), |home| instance.name() == home);
        let located = self.placement.resources.instances.iter().filter(holds).find_map(|instance| Some((instance, instance.placed.machine()?)));
        located.map_or(Ok(None), |(instance, on)| self.on_machine(instance, on))
    }

    fn on_machine(&self, instance: &Instance<InstancePlacement>, on: &Id<{ Kind::Machine }>) -> Result<Option<Server>, DeploymentError> {
        let (name, Some(host)) = (instance.name(), self.hosts.get(on.name())) else { return Ok(None) };
        let Some((engine, stored)) = instance.placed.engine().zip(self.state.services.instances.get(name)) else { return Ok(None) };
        let paths = self.paths.get(name).cloned().unwrap_or_default();
        let policies = self.state.output::<BTreeSet<Policy>>(&machine_address(on.name(), Some(Segment::Runtime)), FIREWALL)?.unwrap_or_default();
        let proxy = self.placement.resources.instances.iter().find(|other| other.category == ServiceKind::ReverseProxy && other.placed.machine() == Some(on)).map(Instance::name);
        let sockets = |access: Access<'_>| access.sockets(instance.category, name, engine, &stored.ports);
        let bridged = sockets(Access::Bridge { proxy })?.map(|sockets| {
            let named = |host: url::Host<String>| if let url::Host::Domain(alias) = host { url::Host::Domain(self.project.container_name(alias)) } else { host };
            sockets.into_iter().map(|(host, port)| (named(host), port)).collect::<Vec<_>>()
        });
        let private = paths.private.keys().map(|&address| {
            let sockets = sockets(Access::Private { proxy: None, hosts: &BTreeMap::from([(name.clone(), address)]) })?;
            let admits = (!policies.is_empty()).then(|| {
                let openings = policies.iter().flat_map(|policy| &policy.private).filter(|opening| opening.address == address);
                openings.filter(|opening| opening.port.is_none_or(|port| stored.ports.values().any(|published| *published == port))).map(|opening| opening.source).collect()
            });
            Ok::<_, DeploymentError>((Path::Private { address, admits }, sockets))
        });
        let near = [(Path::Loopback, sockets(Access::Loopback)?), (Path::Bridge { consumers: paths.local.clone() }, bridged)];
        let endpoints = near.into_iter().map(Ok).chain(private).filter_map(|endpoint| match endpoint {
            Ok((path, sockets)) => Some(Ok(Endpoint { path, sockets: sockets? })),
            Err(error) => Some(Err(error)),
        });
        Ok(Some(Server { name: on.name().clone(), host: host.clone(), endpoints: endpoints.collect::<Result<_, _>>()? }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

pub(crate) fn hosts<'run>(
    (document, named): (&Document, &Environment),
    (inventory, state): (&Inventory, &Snapshot),
    connected: impl IntoIterator<Item = (&'run Name, &'run ssh::Observation, &'run Client)>,
) -> Result<BTreeMap<Name, Host>, DeploymentError> {
    let connected = connected.into_iter().filter_map(|(name, facts, connection)| Some((name.clone(), (facts.addresses()?, connection)))).collect::<BTreeMap<_, _>>();
    let overlays = demand::overlay_addresses(&connected.iter().map(|(name, (addresses, _))| (name.clone(), addresses.clone())).collect(), &inventory.peers);
    let networks = named.networks.iter().map(|network| Ok((&network.id, state.held(&(&network.id).into())?))).collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    let identity = |network: &Id<{ Kind::Network }>| {
        let held = networks.get(network)?.as_ref()?;
        let Identity { id, immutable } = held.identity.clone();
        Some(NetworkIdentity::Cloud { provider: held.scope.as_ref()?.provider.clone(), id, immutable })
    };
    let mesh = document.network.as_ref().map(|mesh| NetworkIdentity::Mesh(mesh.to_string()));
    let observed = connected.into_iter().map(|(name, (addresses, connection))| {
        let machine = named.machines.iter().find(|machine| *machine.id.name() == name);
        let attached = machine.into_iter().flat_map(|machine| named.subnets_for(&machine.id)).flat_map(|(network, subnet)| {
            let peers = named.networks.iter().filter(|other| network.is_peered_with(other)).filter_map(|other| identity(&other.id)).collect::<BTreeSet<_>>();
            let inside = addresses.iter().copied().filter(|address| subnet.cidr.contains(address) && private_address(*address)).collect_vec();
            inside.into_iter().map(move |address| {
                let block = network.blocks.iter().find(|block| block.contains(&address)).copied();
                Interface { address, range: block.unwrap_or(subnet.cidr), network: identity(&network.id), peers: peers.clone() }
            })
        });
        let meshed = overlays.get(&name).into_iter().flatten().map(|&address| Interface { address, range: address.into(), network: mesh.clone(), peers: BTreeSet::new() });
        let interfaces = attached.chain(meshed).collect();
        (name, Host { key: connection.host_key().to_string(), interfaces })
    });
    Ok(observed.collect())
}

pub(crate) async fn select<'contract, K: Ord>(
    docker: &Docker,
    project: &Project,
    machine: &Id<{ Kind::Machine }>,
    candidates: BTreeMap<K, NEVec<Reached<'contract>>>,
) -> Result<BTreeMap<K, Reached<'contract>>, DeploymentError> {
    let endpoints = candidates.values().flatten().flat_map(Reached::dialed).collect::<BTreeSet<_>>();
    let unreached = docker.unreachable(project, &endpoints, Ready::within().into()).await.map_err(|source| PathError::Unreported(machine.clone(), Box::new(source)))?;
    let selected = candidates.into_iter().map(|(contract, candidates)| {
        let dialed = candidates.into_nonempty_iter().map(|reached| {
            let endpoints = reached.dialed();
            (reached, endpoints)
        });
        Ok::<_, DeploymentError>((contract, answering(machine, dialed, &unreached)?))
    });
    selected.collect()
}

// --- [PATHS]

pub(crate) fn paths(placement: &Placement, state: &Snapshot, hosts: &BTreeMap<Name, Host>, grants: &Grants) -> BTreeMap<Name, ConsumerPaths> {
    let admits = |consumer: &Consumer| match consumer.permit {
        Permit::Offered => true,
        Permit::Withdrawn => consumer.holds(),
    };
    let consumers = grants.consumers();
    let instances = placement.resources.instances.iter().map(|instance| {
        let kept = state.services.instances.get(instance.name()).and_then(|held| held.ownership.as_deref()).into_iter().flat_map(|held| held.shares.values());
        let objects = instance.shares.iter().map(|share| &share.owner).chain(kept).collect::<BTreeSet<_>>();
        let granted = objects.into_iter().filter_map(|object| consumers.get(object)).flatten().filter(|consumer| admits(consumer)).collect_vec();
        let current = granted.iter().copied().flat_map(|consumer| consumer.machines().map(move |(_, machine)| opened(&instance.placed.hosting, hosts, &consumer.environment, machine)));
        let former =
            granted.iter().filter(|consumer| consumer.uses.is_none()).filter_map(|consumer| Some(retained(grants.own.contracts.get(&consumer.revision)?.server.as_ref()?, &consumer.environment)));
        (instance.name().clone(), current.chain(former).fold(ConsumerPaths::default(), joined))
    });
    instances.filter(|(_, paths)| *paths != ConsumerPaths::default()).collect()
}

fn opened(hosting: &Hosting, hosts: &BTreeMap<Name, Host>, consumer: &EnvironmentAddress, machine: &Host) -> ConsumerPaths {
    let Hosting::Machine { on, .. } = hosting else { return ConsumerPaths::default() };
    match hosts.get(on.name()) {
        Some(host) if host.is_same(machine) => ConsumerPaths { local: [consumer.clone()].into(), ..ConsumerPaths::default() },
        host => {
            let links = host.into_iter().flat_map(|host| host.links(machine));
            ConsumerPaths { private: grouped(links.map(|(near, far)| (near.address, [IpNet::from(far.address)]))), ..ConsumerPaths::default() }
        }
    }
}

fn retained(server: &Server, consumer: &EnvironmentAddress) -> ConsumerPaths {
    let paths = server.endpoints.iter().map(|endpoint| match &endpoint.path {
        Path::Loopback => ConsumerPaths::default(),
        Path::Bridge { consumers } => ConsumerPaths { local: consumers.iter().filter(|held| *held == consumer).cloned().collect(), ..ConsumerPaths::default() },
        Path::Private { address, admits } => ConsumerPaths { private: BTreeMap::from([(*address, admits.clone().unwrap_or_default())]), ..ConsumerPaths::default() },
    });
    paths.fold(ConsumerPaths::default(), joined)
}

fn described(host: &Host) -> String { host.interfaces.iter().map(ToString::to_string).pad_using(1, |_| "no private address".to_owned()).join(", ") }

fn joined(one: ConsumerPaths, other: ConsumerPaths) -> ConsumerPaths { ConsumerPaths { local: &one.local | &other.local, private: grouped(iter::chain(one.private, other.private)) } }
