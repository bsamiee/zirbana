use core::{fmt, iter, net::IpAddr};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NETWORKS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkIdentity {
    Mesh(String),
    #[non_exhaustive]
    Cloud {
        provider: String,
        immutable: String,
    },
}

impl NetworkIdentity {
    pub fn cloud(provider: String, immutable: &str) -> Self { Self::Cloud { provider, immutable: immutable.to_ascii_lowercase() } }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Network {
    pub name: String,
    pub declared_by: String,
    pub identity: Option<NetworkIdentity>,
    pub prefixes: BTreeSet<IpNet>,
    pub peers: BTreeMap<String, Peer>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Peer {
    pub identity: Option<NetworkIdentity>,
    pub prefixes: BTreeSet<IpNet>,
}

impl Network {
    pub const fn new(name: String, declared_by: String) -> Self { Self { name, declared_by, identity: None, prefixes: BTreeSet::new(), peers: BTreeMap::new() } }

    pub const fn is_encrypted(&self) -> bool { matches!(self.identity, Some(NetworkIdentity::Mesh(_))) }

    fn is_named_as(&self, other: &Self) -> bool { self.name == other.name && self.declared_by == other.declared_by }

    fn is_peered_with(&self, other: &Self) -> bool {
        let is_listed = |one: &Self, other: &Self| {
            let is_named = one.declared_by == other.declared_by && one.peers.contains_key(&other.name);
            is_named || other.identity.is_some() && one.peers.values().any(|peer| peer.identity == other.identity)
        };
        is_listed(self, other) || is_listed(other, self)
    }

    fn contains(&self, address: IpNet) -> bool { self.prefixes.iter().any(|prefix| prefix.contains(&address)) }
}

// --- [HOSTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    #[schemars(with = "String")]
    pub range: IpNet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<IpAddr>,
}

impl Attachment {
    pub fn extent(&self) -> IpNet { self.address.map_or(self.range, IpNet::from) }
}

impl fmt::Display for Attachment {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.address {
            Some(address) => write!(out, "{address}"),
            None => write!(out, "an address in {}", self.range),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[display("{attachment} in {}", network.name)]
pub struct Interface<H> {
    pub device: Option<String>,
    pub network: Network,
    pub attachment: Attachment,
    pub masquerade: Option<Attachment>,
    pub routes: BTreeMap<IpNet, H>,
    pub forwards: bool,
}

impl<H> Interface<H> {
    pub const fn new(network: Network, attachment: Attachment) -> Self { Self { device: None, network, attachment, masquerade: None, routes: BTreeMap::new(), forwards: false } }

    fn is_attached_to(&self, other: &Self) -> bool {
        let is_in_range = || self.network.contains(other.attachment.extent()) && other.network.contains(self.attachment.extent());
        match (&self.network.identity, &other.network.identity) {
            _ if self.network.declared_by == other.network.declared_by => self.network.name == other.network.name,
            (Some(one), Some(two)) => one == two,
            (Some(NetworkIdentity::Mesh(_)), None) | (None, Some(NetworkIdentity::Mesh(_))) => false,
            (Some(NetworkIdentity::Cloud { .. }), None) | (None, Some(NetworkIdentity::Cloud { .. }) | None) => is_in_range(),
        }
    }

    fn next_hop(&self, destination: IpNet, network: &Network) -> Option<&H> {
        let local = network.prefixes.iter().filter(|prefix| prefix.contains(&destination)).map(IpNet::prefix_len).max();
        let overriding = self.routes.iter().filter(|(to, _)| to.contains(&destination) && local.is_none_or(|local| to.prefix_len() >= local));
        overriding.max_by_key(|(to, _)| to.prefix_len()).map(|(_, hop)| hop)
    }

    pub(crate) const fn is_ipv4(&self) -> bool { matches!(self.attachment.range, IpNet::V4(_)) }

    pub fn visitors(&self) -> impl Iterator<Item = Opening> {
        let Network { identity, prefixes, peers, .. } = &self.network;
        let (device, sources) = match identity {
            Some(NetworkIdentity::Mesh(_)) => (self.device.clone(), self.device.iter().flat_map(|_| [Ipv4Net::default().into(), Ipv6Net::default().into()]).collect::<Vec<IpNet>>()),
            Some(NetworkIdentity::Cloud { .. }) | None => (None, iter::chain(prefixes, peers.values().flat_map(|peer| &peer.prefixes)).copied().collect()),
        };
        let addressed = sources.into_iter().cartesian_product(self.attachment.address).filter(|(source, address)| source.addr().is_ipv4() == address.is_ipv4());
        addressed.map(move |(source, address)| Opening { source, device: device.clone(), address })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host<H> {
    pub id: H,
    pub addresses: BTreeSet<IpAddr>,
    pub egress: Option<BTreeSet<IpNet>>,
    pub interfaces: Vec<Interface<H>>,
}

impl<H> Host<H> {
    pub const fn new(id: H) -> Self { Self { id, addresses: BTreeSet::new(), egress: None, interfaces: Vec::new() } }

    pub fn identified<I>(self, mut by: impl FnMut(H) -> I) -> Host<I> {
        let id = by(self.id);
        let interfaces = self.interfaces.into_iter().map(|interface| Interface { routes: interface.routes.into_iter().map(|(to, host)| (to, by(host))).collect(), ..interface });
        Host { id, interfaces: interfaces.collect(), ..self }
    }

    fn passes(&self, source: &Interface<H>) -> bool { self.interfaces.iter().any(|own| own.forwards && own.network.is_named_as(&source.network) && own.is_ipv4() == source.is_ipv4()) }
}

impl<H: Clone + Ord> Host<H> {
    fn joined(self, other: Self) -> Self {
        let interfaces = iter::chain(self.interfaces, other.interfaces).collect();
        let egress = iter::chain(self.egress, other.egress).reduce(|one, two| &one | &two);
        Self { id: self.id, addresses: &self.addresses | &other.addresses, egress, interfaces }
    }

    fn routes(&self, to: &Self, topology: &Topology<H>) -> impl Iterator<Item = Route<H>> {
        let ends = self.interfaces.iter().cartesian_product(&to.interfaces);
        ends.filter_map(|(near, far)| to.route(far, (&self.id, near), topology).and(self.route(near, (&to.id, far), topology)))
    }

    fn route(&self, from: &Interface<H>, (host, to): (&H, &Interface<H>), topology: &Topology<H>) -> Option<Route<H>> {
        let destination = to.attachment.extent();
        let is_connected = |interface: &Interface<H>| interface.is_attached_to(to) && interface.attachment.range.contains(&destination);
        let is_own = to.attachment.address.is_some_and(|address| self.addresses.contains(&address));
        let network = from.network.name.clone();
        let within = |network| match from.network.identity {
            Some(NetworkIdentity::Mesh(_)) => Carrier::Mesh { network, device: to.device.clone() },
            Some(NetworkIdentity::Cloud { .. }) | None => Carrier::Network { network },
        };
        let (through, carrier) = match from.next_hop(destination, &to.network) {
            _ if is_own || from.is_ipv4() != to.is_ipv4() => None,
            _ if self.interfaces.iter().any(is_connected) => is_connected(from).then(|| (None, within(network))),
            _ if !from.is_attached_to(to) && !from.network.is_peered_with(&to.network) => None,
            Some(gateway) if ![&self.id, host].contains(&gateway) => topology.host(gateway)?.passes(from).then(|| (Some(gateway.clone()), Carrier::Network { network })),
            _ if from.is_attached_to(to) => Some((None, within(network))),
            _ => Some((None, Carrier::Peering { network, peer: to.network.name.clone() })),
        }?;
        Some(Route { through, carrier, to: Some(to.attachment), from: Some([from.masquerade.unwrap_or(from.attachment).extent()].into()) })
    }
}

impl<H> fmt::Display for Host<H> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.interfaces.as_slice() {
            [] => write!(out, "no private address"),
            interfaces => write!(out, "{}", interfaces.iter().format(", ")),
        }
    }
}

// --- [ROUTES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Reach {
    Machine,
    Mesh,
    Private,
    Internet,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Carrier {
    #[display("on the same machine")]
    Bridge,
    #[display("on the same machine")]
    Loopback,
    #[display("on the same machine")]
    Own,
    #[display("over {network}")]
    Mesh {
        network: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        device: Option<String>,
    },
    #[display("in {network}")]
    Network { network: String },
    #[display("from {network} to its peer {peer}")]
    Peering { network: String, peer: String },
    #[display("over the internet")]
    Internet,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{carrier}{}", through.iter().format_with("", |host, write| write(&format_args!(" through {host}"))))]
#[display(bound(H: fmt::Display))]
pub struct Route<H> {
    pub through: Option<H>,
    pub carrier: Carrier,
    pub to: Option<Attachment>,
    #[schemars(with = "Option<BTreeSet<String>>")]
    pub from: Option<BTreeSet<IpNet>>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Opening {
    pub source: IpNet,
    pub device: Option<String>,
    pub address: IpAddr,
}

impl<H> Route<H> {
    pub const fn new(carrier: Carrier) -> Self { Self { through: None, carrier, to: None, from: None } }

    pub fn identified<I>(self, by: impl FnOnce(H) -> I) -> Route<I> { Route { through: self.through.map(by), ..self } }

    pub const fn reach(&self) -> Reach {
        match self.carrier {
            Carrier::Bridge | Carrier::Loopback | Carrier::Own => Reach::Machine,
            Carrier::Mesh { .. } => Reach::Mesh,
            Carrier::Network { .. } | Carrier::Peering { .. } => Reach::Private,
            Carrier::Internet => Reach::Internet,
        }
    }

    pub fn opening(&self) -> Option<Opening> {
        let to = self.to?;
        let device = if let Carrier::Mesh { device, .. } = &self.carrier { Some(device.clone()?) } else { None };
        Some(Opening { source: self.from.iter().flatten().copied().find(|source| *source != to.extent())?, device, address: to.address? })
    }
}

// --- [TOPOLOGIES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Topology<H: Ord>(BTreeMap<H, Host<H>>);

impl<H: Clone + Ord> Topology<H> {
    pub fn new(hosts: impl IntoIterator<Item = Host<H>>) -> Self {
        let hosts = hosts.into_iter().sorted_by(|one, two| one.id.cmp(&two.id)).chunk_by(|host| host.id.clone());
        Self(hosts.into_iter().filter_map(|(id, facts)| Some((id, facts.reduce(Host::joined)?))).collect())
    }

    pub fn host(&self, id: &H) -> Option<&Host<H>> { self.0.get(id) }

    pub fn hosts(&self) -> impl Iterator<Item = &Host<H>> { self.0.values() }

    pub fn joined(&self) -> BTreeSet<(H, H)> {
        let pairs = self.0.values().array_combinations::<2>().filter(|[one, two]| one.routes(two, self).next().is_some());
        pairs.flat_map(|[one, two]| [(one.id.clone(), two.id.clone()), (two.id.clone(), one.id.clone())]).collect()
    }

    pub fn between(&self, from: &H, to: &H) -> impl Iterator<Item = Route<H>> { self.host(from).zip(self.host(to)).into_iter().flat_map(|(from, to)| from.routes(to, self)).sorted_unstable().dedup() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub const fn is_private(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => address.is_private() || address.is_shared(),
        IpAddr::V6(address) => address.is_unique_local(),
    }
}
