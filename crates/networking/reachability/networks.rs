use core::net::{IpAddr, SocketAddr};
use core::{fmt, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::rules::{INTERNET, Source};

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
pub struct Peer {
    pub identity: Option<NetworkIdentity>,
    pub prefixes: BTreeSet<IpNet>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Network {
    pub name: String,
    pub declared_by: String,
    pub identity: Option<NetworkIdentity> = None,
    pub prefixes: BTreeSet<IpNet> = BTreeSet::new(),
    pub peers: BTreeMap<String, Peer> = BTreeMap::new(),
}

impl Network {
    pub const fn is_encrypted(&self) -> bool { matches!(self.identity, Some(NetworkIdentity::Mesh(_))) }
    pub fn ranges(&self) -> impl Iterator<Item = IpNet> { self.prefixes.iter().chain(self.peers.values().flat_map(|peer| &peer.prefixes)).copied() }

    fn is_named_as(&self, other: &Self) -> bool { self.name == other.name && self.declared_by == other.declared_by }
    fn contains(&self, address: IpNet) -> bool { self.prefixes.iter().any(|prefix| prefix.contains(&address)) }

    fn is_peered_with(&self, other: &Self) -> bool {
        let is_listed = |one: &Self, other: &Self| {
            let is_named = one.declared_by == other.declared_by && one.peers.contains_key(&other.name);
            is_named || other.identity.is_some() && one.peers.values().any(|peer| peer.identity == other.identity)
        };
        is_listed(self, other) || is_listed(other, self)
    }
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
    pub(crate) fn extent(&self) -> IpNet { self.address.map_or(self.range, IpNet::from) }
}

impl From<IpAddr> for Attachment {
    fn from(address: IpAddr) -> Self { Self { range: address.into(), address: Some(address) } }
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
    pub routes: BTreeMap<IpNet, H>,
    pub forwards: bool,
}

impl<H> Interface<H> {
    pub const fn new(network: Network, attachment: Attachment) -> Self { Self { device: None, network, attachment, routes: BTreeMap::new(), forwards: false } }

    pub fn visitors(&self, port: NonZero<u16>) -> impl Iterator<Item = (SocketAddr, Source)> {
        let (interface, sources) = match self.network.identity {
            Some(NetworkIdentity::Mesh(_)) => (self.device.clone(), self.device.iter().flat_map(|_| INTERNET).collect::<Vec<_>>()),
            Some(NetworkIdentity::Cloud { .. }) | None => (None, self.network.ranges().collect()),
        };
        let addressed = sources.into_iter().cartesian_product(self.attachment.address).filter(|(range, address)| range.addr().is_ipv4() == address.is_ipv4());
        addressed.map(move |(range, address)| (SocketAddr::new(address, port.get()), Source { range, interface: interface.clone() }))
    }

    pub(crate) const fn is_ipv4(&self) -> bool { matches!(self.attachment.range, IpNet::V4(_)) }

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
}

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for every type of ID")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host<H> {
    pub id: H,
    pub addresses: BTreeSet<IpAddr> = BTreeSet::new(),
    pub public: BTreeSet<IpAddr> = BTreeSet::new(),
    pub egress: Option<BTreeSet<IpNet>> = None,
    pub interfaces: Vec<Interface<H>> = Vec::new(),
}

impl<H> Host<H> {
    pub fn identified<I>(self, mut by: impl FnMut(H) -> I) -> Host<I> {
        let id = by(self.id);
        let interfaces = self.interfaces.into_iter().map(|interface| Interface { routes: interface.routes.into_iter().map(|(to, host)| (to, by(host))).collect(), ..interface });
        Host { id, interfaces: interfaces.collect(), ..self }
    }

    pub fn underlay(self) -> Self {
        let interfaces = self.interfaces.into_iter().filter(|interface| !interface.network.is_encrypted());
        Self { addresses: BTreeSet::new(), interfaces: interfaces.collect(), ..self }
    }

    pub(crate) fn exits(&self) -> impl Iterator<Item = Route<H>> {
        let families = self.egress.iter().flatten().copied().into_group_map_by(|range| range.addr().is_ipv4());
        let sources = families.into_values().map(|ranges| Some(ranges.into_iter().collect())).pad_using(1, move |_| self.egress.clone());
        sources.map(|from| Route { from, ..Route::new(Carrier::Internet) })
    }

    fn passes(&self, source: &Interface<H>) -> bool { self.interfaces.iter().any(|own| own.forwards && own.network.is_named_as(&source.network) && own.is_ipv4() == source.is_ipv4()) }
}

impl<H: Clone + Ord> Host<H> {
    fn joined(self, other: Self) -> Self {
        let interfaces = iter::chain(self.interfaces, other.interfaces).collect();
        let egress = iter::chain(self.egress, other.egress).reduce(|one, two| &one | &two);
        Self { id: self.id, addresses: &self.addresses | &other.addresses, public: &self.public | &other.public, egress, interfaces }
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
        Some(Route { through, carrier, to: Some(to.attachment), from: Some([from.attachment.extent()].into()) })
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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

impl<H> Route<H> {
    pub(crate) const fn new(carrier: Carrier) -> Self { Self { through: None, carrier, to: None, from: None } }

    pub const fn reach(&self) -> Reach {
        match self.carrier {
            Carrier::Bridge | Carrier::Loopback | Carrier::Own => Reach::Machine,
            Carrier::Mesh { .. } => Reach::Mesh,
            Carrier::Network { .. } | Carrier::Peering { .. } => Reach::Private,
            Carrier::Internet => Reach::Internet,
        }
    }

    pub fn opening(&self) -> Option<(IpAddr, Source)> {
        let to = self.to?;
        let interface = if let Carrier::Mesh { device, .. } = &self.carrier { Some(device.clone()?) } else { None };
        Some((to.address?, Source { range: self.from.iter().flatten().copied().find(|range| *range != to.extent())?, interface }))
    }

    pub fn identified<I>(self, by: impl FnOnce(H) -> I) -> Route<I> { Route { through: self.through.map(by), ..self } }
}

// --- [TOPOLOGIES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Topology<H: Ord>(BTreeMap<H, Host<H>>);

impl<H: Clone + Ord> Topology<H> {
    pub fn new(hosts: impl IntoIterator<Item = Host<H>>) -> Self {
        let hosts = hosts.into_iter().map(|host| {
            let attached = host.interfaces.iter().filter_map(|interface| interface.attachment.address);
            Host { addresses: attached.chain(host.addresses).collect(), ..host }
        });
        let hosts = hosts.sorted_by(|one, two| one.id.cmp(&two.id)).chunk_by(|host| host.id.clone());
        Self(hosts.into_iter().filter_map(|(id, facts)| Some((id, facts.reduce(Host::joined)?))).collect())
    }

    pub fn host(&self, id: &H) -> Option<&Host<H>> { self.0.get(id) }
    pub fn hosts(&self) -> impl Iterator<Item = &Host<H>> { self.0.values() }

    pub fn joined(&self) -> BTreeSet<(H, H)> {
        let pairs = self.0.values().array_combinations::<2>().filter(|[one, two]| one.routes(two, self).next().is_some());
        pairs.flat_map(|[one, two]| [(one.id.clone(), two.id.clone()), (two.id.clone(), one.id.clone())]).collect()
    }

    pub fn between(&self, from: &H, to: &H) -> impl Iterator<Item = Route<H>> { self.host(from).zip(self.host(to)).into_iter().flat_map(|(from, to)| from.routes(to, self)).sorted_unstable().dedup() }

    pub fn underlay_sources(&self, to: &H) -> BTreeSet<IpNet> { self.0.keys().filter(|from| *from != to).filter_map(|from| self.underlay(from, to)?.from).flatten().collect() }

    pub fn underlay(&self, from: &H, to: &H) -> Option<Route<H>> {
        let private = self.between(from, to).filter(|route| route.reach() != Reach::Mesh).min_by_key(|route| route.to.is_none_or(|to| to.address.is_none()));
        private.or_else(|| {
            let exits = self.host(from)?.exits().collect::<Vec<_>>();
            self.host(to)?.public.iter().cartesian_product(exits).find_map(|(&address, route)| {
                let has_source = route.from.as_ref().is_none_or(|ranges| ranges.iter().any(|range| range.addr().is_ipv4() == address.is_ipv4()));
                has_source.then(|| Route { to: Some(address.into()), ..route })
            })
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub const fn is_private(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => address.is_private() || address.is_shared(),
        IpAddr::V6(address) => address.is_unique_local(),
    }
}
