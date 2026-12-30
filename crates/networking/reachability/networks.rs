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
    #[must_use]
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
    #[must_use]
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
    #[must_use]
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NextHop<H> {
    Host(H),
    Blackhole,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[display("{attachment} in {}", network.name)]
pub struct Interface<H> {
    pub device: Option<String>,
    pub network: Network,
    pub attachment: Attachment,
    pub masquerade: Option<Attachment>,
    pub routes: BTreeMap<IpNet, NextHop<H>>,
    pub forwards: bool,
}

impl<H> Interface<H> {
    fn is_attached_to(&self, other: &Self) -> bool {
        let is_in_range = || self.network.contains(other.attachment.extent()) && other.network.contains(self.attachment.extent());
        match (&self.network.identity, &other.network.identity) {
            _ if self.network.declared_by == other.network.declared_by => self.network.name == other.network.name,
            (Some(one), Some(two)) => one == two,
            (Some(NetworkIdentity::Mesh(_)), None) | (None, Some(NetworkIdentity::Mesh(_))) => false,
            (Some(NetworkIdentity::Cloud { .. }), None) | (None, Some(NetworkIdentity::Cloud { .. }) | None) => is_in_range(),
        }
    }

    fn next_hop(&self, destination: IpNet, network: &Network) -> Option<&NextHop<H>> {
        let local = network.prefixes.iter().filter(|prefix| prefix.contains(&destination)).map(IpNet::prefix_len).max();
        let overriding = self.routes.iter().filter(|(to, _)| to.contains(&destination) && local.is_none_or(|local| to.prefix_len() >= local));
        overriding.max_by_key(|(to, _)| to.prefix_len()).map(|(_, hop)| hop)
    }

    pub(crate) const fn is_ipv4(&self) -> bool { matches!(self.attachment.range, IpNet::V4(_)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host<H> {
    pub id: H,
    pub addresses: BTreeSet<IpAddr>,
    pub egress: Option<BTreeSet<IpNet>>,
    pub interfaces: Vec<Interface<H>>,
}

impl<H> Host<H> {
    #[must_use]
    pub fn identified<I>(self, mut by: impl FnMut(H) -> I) -> Host<I> {
        let interfaces = self.interfaces.into_iter().map(|Interface { device, network, attachment, masquerade, routes, forwards }| {
            let routes = routes.into_iter().map(|(to, hop)| match hop {
                NextHop::Host(host) => (to, NextHop::Host(by(host))),
                NextHop::Blackhole => (to, NextHop::Blackhole),
            });
            Interface { device, network, attachment, masquerade, routes: routes.collect(), forwards }
        });
        let interfaces = interfaces.collect();
        Host { id: by(self.id), addresses: self.addresses, egress: self.egress, interfaces }
    }

    pub(crate) fn visitors(&self) -> impl Iterator<Item = Opening> {
        self.interfaces.iter().filter_map(|interface| Some((interface, interface.attachment.address?))).flat_map(|(interface, address)| {
            let Network { identity, prefixes, peers, .. } = &interface.network;
            let device = interface.device.clone();
            let sources = match (identity, address) {
                (Some(NetworkIdentity::Mesh(_)), _) if device.is_none() => BTreeSet::new(),
                (Some(NetworkIdentity::Mesh(_)), IpAddr::V4(_)) => [IpNet::from(Ipv4Net::default())].into(),
                (Some(NetworkIdentity::Mesh(_)), IpAddr::V6(_)) => [IpNet::from(Ipv6Net::default())].into(),
                (Some(NetworkIdentity::Cloud { .. }) | None, _) => {
                    let ranges = iter::chain(prefixes, peers.values().flat_map(|peer| &peer.prefixes));
                    ranges.copied().filter(|range| matches!(range, IpNet::V4(_)) == address.is_ipv4()).collect()
                }
            };
            let device = device.filter(|_| matches!(identity, Some(NetworkIdentity::Mesh(_))));
            sources.into_iter().map(move |source| Opening { source, device: device.clone(), address })
        })
    }

    fn passes(&self, source: &Interface<H>) -> bool { self.interfaces.iter().any(|own| own.forwards && own.network.is_named_as(&source.network) && own.is_ipv4() == source.is_ipv4()) }
}

impl<H: Clone + Ord> Host<H> {
    fn joined(self, other: Self) -> Self {
        let interfaces = iter::chain(self.interfaces, other.interfaces).collect();
        let egress = iter::chain(self.egress, other.egress).reduce(|one, two| &one | &two);
        Self { id: self.id, addresses: &self.addresses | &other.addresses, egress, interfaces }
    }

    fn links(&self, to: &Self, topology: &Topology<H>) -> impl Iterator<Item = Link<H>> {
        let ends = self.interfaces.iter().cartesian_product(&to.interfaces);
        let joined = ends.filter_map(|(near, far)| to.link(far, (&self.id, near), topology).and(self.link(near, (&to.id, far), topology)));
        joined.sorted_unstable().dedup()
    }

    fn link(&self, from: &Interface<H>, (host, to): (&H, &Interface<H>), topology: &Topology<H>) -> Option<Link<H>> {
        let destination = to.attachment.extent();
        let is_connected = |interface: &Interface<H>| interface.is_attached_to(to) && interface.attachment.range.contains(&destination);
        let is_own = to.attachment.address.is_some_and(|address| self.addresses.contains(&address));
        let network = from.network.name.clone();
        let within = |network: String| match from.network.identity {
            Some(NetworkIdentity::Mesh(_)) => Carrier::Mesh { network, device: to.device.clone() },
            Some(NetworkIdentity::Cloud { .. }) | None => Carrier::Network { network },
        };
        let carrier = match from.next_hop(destination, &to.network) {
            _ if is_own || from.is_ipv4() != to.is_ipv4() => None,
            _ if self.interfaces.iter().any(is_connected) => is_connected(from).then(|| within(network)),
            _ if !from.is_attached_to(to) && !from.network.is_peered_with(&to.network) => None,
            Some(NextHop::Blackhole) => None,
            Some(NextHop::Host(gateway)) if ![&self.id, host].contains(&gateway) => topology.host(gateway)?.passes(from).then(|| Carrier::Gateway { network, host: gateway.clone() }),
            Some(NextHop::Host(_)) | None if from.is_attached_to(to) => Some(within(network)),
            Some(NextHop::Host(_)) | None => Some(Carrier::Peering { network, peer: to.network.name.clone() }),
        }?;
        Some(Link { carrier, to: to.attachment, from: from.masquerade.unwrap_or(from.attachment) })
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

// --- [LINKS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Carrier<H> {
    #[display("over {network}")]
    Mesh {
        network: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<String>,
    },
    #[display("in {network}")]
    Network { network: String },
    #[display("from {network} to its peer {peer}")]
    Peering { network: String, peer: String },
    #[display("in {network} through {host}")]
    Gateway { network: String, host: H },
}

impl<H> Carrier<H> {
    #[must_use]
    pub fn identified<I>(self, by: impl FnOnce(H) -> I) -> Carrier<I> {
        match self {
            Self::Mesh { network, device } => Carrier::Mesh { network, device },
            Self::Network { network } => Carrier::Network { network },
            Self::Peering { network, peer } => Carrier::Peering { network, peer },
            Self::Gateway { network, host } => Carrier::Gateway { network, host: by(host) },
        }
    }

    #[must_use]
    pub const fn is_encrypted(&self) -> bool { matches!(self, Self::Mesh { .. }) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{from} to {to} {carrier}")]
pub struct Link<H> {
    pub carrier: Carrier<H>,
    pub to: Attachment,
    pub from: Attachment,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Opening {
    pub source: IpNet,
    pub device: Option<String>,
    pub address: IpAddr,
}

impl<H> Link<H> {
    #[must_use]
    pub fn opening(&self) -> Option<Opening> {
        let device = match &self.carrier {
            Carrier::Mesh { device, .. } => Some(device.clone()?),
            Carrier::Network { .. } | Carrier::Peering { .. } | Carrier::Gateway { .. } => None,
        };
        Some(Opening { source: self.from.extent(), device, address: self.to.address? })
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

    #[must_use]
    pub fn host(&self, id: &H) -> Option<&Host<H>> { self.0.get(id) }

    pub fn hosts(&self) -> impl Iterator<Item = &Host<H>> { self.0.values() }

    #[must_use]
    pub fn links(&self) -> Links<H> {
        let links = self.0.iter().map(|(id, from)| {
            let others = self.0.iter().filter(|(other, _)| *other != id).map(|(other, to)| (other.clone(), from.links(to, self).collect::<Vec<_>>()));
            (id.clone(), others.filter(|(_, links)| !links.is_empty()).collect::<BTreeMap<_, _>>())
        });
        Links(links.filter(|(_, links)| !links.is_empty()).collect())
    }

    pub fn between(&self, from: &H, to: &H) -> impl Iterator<Item = Link<H>> { self.0.get(from).zip(self.0.get(to)).into_iter().flat_map(|(from, to)| from.links(to, self)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Links<H: Ord>(BTreeMap<H, BTreeMap<H, Vec<Link<H>>>>);

impl<H: Ord> Links<H> {
    #[must_use]
    pub fn between(&self, from: &H, to: &H) -> &[Link<H>] { self.0.get(from).and_then(|links| links.get(to)).map_or_default(Vec::as_slice) }

    pub fn iter(&self) -> impl Iterator<Item = (&H, &H, &Link<H>)> { self.0.iter().flat_map(|(from, links)| links.iter().flat_map(move |(to, links)| links.iter().map(move |link| (from, to, link)))) }

    #[must_use]
    pub fn only(self, pairs: &BTreeSet<(&H, &H)>) -> Self {
        let selected = self.0.into_iter().map(|(from, links)| {
            let links = links.into_iter().filter(|(to, _)| pairs.contains(&(&from, to))).collect::<BTreeMap<_, _>>();
            (from, links)
        });
        Self(selected.filter(|(_, links)| !links.is_empty()).collect())
    }
}

impl<H: Ord> Default for Links<H> {
    fn default() -> Self { Self(BTreeMap::new()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn is_private(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => address.is_private() || address.is_shared(),
        IpAddr::V6(address) => address.is_unique_local(),
    }
}
