use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use core::str::FromStr;
use core::{fmt, iter};
use std::collections::BTreeSet;

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::Url;

use crate::contract::{Role, builder};
use crate::definition::{Lookup, Occurrences, duplicates, unhonored};
use crate::environment::Environment;
use crate::errors::{By, Field, Refusal, Rule, Subject};
use crate::identity::{Id, Kind};
use crate::names::VariableName;
use crate::provider::tailscale;

pub mod vpc;

use self::vpc::NetworkProvider;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::AsRef, derive_more::Display)]
pub struct Endpoint(Url);

impl TryFrom<Url> for Endpoint {
    type Error = Refusal;

    fn try_from(url: Url) -> Result<Self, Refusal> {
        match url.scheme() {
            "http" | "https" if url.has_host() => Ok(Self(url)),
            _ => Err(Refusal::Value { rule: Rule::HttpEndpoint, found: url.into() }),
        }
    }
}

impl FromStr for Endpoint {
    type Err = Refusal;

    fn from_str(text: &str) -> Result<Self, Refusal> { Url::parse(text).map_err(|reason| Refusal::Value { rule: Rule::Uri(reason), found: text.to_owned() }).and_then(Self::try_from) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "Private access over an existing overlay. Independent of cloud and container networking.")]
pub enum Network {
    #[serde(rename = "tailscale.tailnet")]
    #[schemars(transform = builder(&["tailnet"]))]
    Tailscale { tailnet: String, credential: Option<VariableName> },
    #[serde(rename = "netbird.network")]
    #[schemars(transform = builder(&["endpoint"]))]
    Netbird {
        #[schemars(with = "String", description = "Management API root, including its API path. Hosted and self-managed endpoints use the same contract.")]
        endpoint: Url,
        credential: Option<VariableName>,
    },
}

impl Network {
    #[must_use]
    pub const fn credential(&self) -> &'static [&'static [&'static str]] {
        match self {
            Self::Tailscale { .. } => tailscale::CREDENTIAL,
            Self::Netbird { .. } => &[&["NETBIRD_TOKEN"]],
        }
    }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Tailscale { credential, .. } | Self::Netbird { credential, .. } => credential.as_ref(),
        }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tailscale { tailnet, .. } => write!(f, "Tailscale {tailnet}"),
            Self::Netbird { endpoint, .. } => write!(f, "NetBird {}", endpoint.origin().ascii_serialization()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "subnet", module: "zirbana", positional: vec!["cidr"] })]
pub struct Subnet {
    pub cidr: IpNet,
    #[serde(default)]
    pub machines: Vec<Id<{ Kind::Machine }>>,
    #[serde(default)]
    pub routes: Vec<StaticRoute>,
    #[schemars(description = "Provider availability zone or region for this subnet.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[schemars(description = "Native identity of an existing subnet to adopt.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing: Option<String>,
    #[schemars(description = "Managed IPv4 outbound translation for this subnet, with an optional fixed address.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nat: Option<Nat>,
}

impl Subnet {
    #[must_use]
    pub fn gateway(&self, address: IpAddr) -> Option<&Id<{ Kind::Machine }>> {
        (!self.cidr.contains(&address)).then(|| self.routes.iter().filter(|route| route.to.contains(&address)).max_by_key(|route| route.to.prefix_len())).flatten().map(|route| &route.via)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "staticRoute", module: "zirbana", positional: vec!["to", "via"] })]
pub struct StaticRoute {
    pub to: IpNet,
    #[schemars(description = "The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet.")]
    pub via: Id<{ Kind::Machine }>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "nat", module: "zirbana", positional: vec![] })]
pub struct Nat {
    #[schemars(description = "Native identity of an existing NAT gateway to adopt.")]
    pub existing: Option<String>,
    #[schemars(description = "Provider plan capacity, for providers that require a sized gateway.")]
    pub size: Option<NonZero<u64>>,
    #[schemars(description = "An allocated, unassigned public IPv4 address from the provider account.")]
    pub address: Option<Ipv4Addr>,
    #[schemars(description = "A separate provider subnet with public egress when the gateway must live outside this private subnet.")]
    pub uplink: Option<Ipv4Net>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn broken(environment: &Environment) -> Vec<Refusal> {
    let within = Subject::from(&environment.id);
    let machines = Occurrences::new(environment.machines.iter().map(|machine| (&machine.id, machine)));
    let names = environment.networks.iter().map(|network| Subject::Network(network.name.clone()));
    let repeated = duplicates(names, within.clone());
    let topology = Occurrences::new(environment.networks.iter().map(|network| (&network.name, network)));
    let links = environment.networks.iter().flat_map(|network| network.peers.iter().map(move |peer| (network, peer)));
    let peer_faults = environment.networks.iter().flat_map(|network| {
        let subject = Subject::Network(network.name.clone());
        let refused = |by| unhonored(subject.clone(), Field::On, by, &within);
        network
            .peers
            .iter()
            .unique()
            .flat_map(|peer| {
                let remote = match (network.name == *peer, topology.get(peer)) {
                    (true, _) | (_, Lookup::Missing) => {
                        return vec![Refusal::Unresolved { subject: subject.clone(), names: Subject::Network(peer.clone()), within: Box::new(within.clone()) }];
                    }
                    (false, Lookup::Ambiguous) => return Vec::new(),
                    (false, Lookup::Found(remote)) => remote,
                };
                let compatible = match (&network.provider, &remote.provider) {
                    (Some(NetworkProvider::Aws { .. }), Some(NetworkProvider::Aws { .. }))
                    | (Some(NetworkProvider::Azure { .. }), Some(NetworkProvider::Azure { .. }))
                    | (Some(NetworkProvider::Google { .. }), Some(NetworkProvider::Google { .. })) => true,
                    (Some(left @ NetworkProvider::Digitalocean { .. }), Some(right @ NetworkProvider::Digitalocean { .. })) => left.credential_scope() == right.credential_scope(),
                    _ => false,
                };
                let overlap = network
                    .blocks
                    .iter()
                    .flat_map(|local| remote.blocks.iter().filter(move |other| local.contains(*other) || other.contains(local)).map(|other| refused(By::Overlap(*other))));
                (!compatible).then(|| refused(By::PeeringProvider)).into_iter().chain(overlap).collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    });
    let peers = crate::errors::grouped::<_, _, Vec<_>>(links.map(|(network, peer)| {
        let name = &network.name;
        ((name.min(peer), name.max(peer)), [Subject::Network(name.clone())])
    }));
    let duplicate_peers = peers.into_iter().filter(|(_, declarations)| declarations.len() > 1).filter_map(|((network, peer), declarations)| {
        NEBTreeSet::try_from_set(declarations.into_iter().collect()).map(|by| Refusal::Duplicate { subject: Subject::Peering { network: network.clone(), peer: peer.clone() }, by })
    });
    let networks = environment.networks.iter().flat_map(|network| {
        let subject = Subject::Network(network.name.clone());
        let refuse = |range, by| unhonored(subject.clone(), Field::Prefix(range), by, &within);
        let prefix = |range: IpNet| (range != range.trunc()).then(|| refuse(range, By::HostBits(range.trunc())));
        let blocks = network.blocks.iter().map(IpNet::trunc).collect::<BTreeSet<_>>();
        let subnets = network.subnets.iter().map(|subnet| subnet.cidr.trunc()).collect::<BTreeSet<_>>();
        let gateways = crate::errors::grouped::<_, _, BTreeSet<_>>(network.subnets.iter().flat_map(|subnet| subnet.machines.iter().map(move |machine| (machine, [subnet.cidr.trunc()]))));
        let parents = |range: IpNet| iter::successors(range.supernet(), IpNet::supernet);
        let overlaps = |ranges: &BTreeSet<IpNet>| ranges.iter().filter_map(|&range| parents(range).find(|net| ranges.contains(net)).map(|outer| refuse(range, By::Overlap(outer)))).collect::<Vec<_>>();
        let blocks_twice = duplicates(network.blocks.iter().map(|block| Subject::Prefix(block.trunc())), subject.clone());
        let subnets_twice = duplicates(network.subnets.iter().map(|subnet| Subject::Prefix(subnet.cidr.trunc())), subject.clone());
        let private = network.subnets.iter().flat_map(|subnet| {
            let cidr = subnet.cidr;
            let canonical = cidr.trunc();
            let members = subnet.machines.iter().collect::<BTreeSet<_>>();
            let unknown = members.iter().filter_map(|&id| match machines.get(id) {
                Lookup::Missing => Some(Refusal::Unresolved { subject: subject.clone(), names: Subject::from(id), within: Box::new(within.clone()) }),
                Lookup::Found(machine) if network.provider.as_ref().is_some_and(|provider| !provider.hosts(&machine.capacity)) =>
                    Some(unhonored(Subject::from(id), Field::Prefix(cidr), By::NetworkMember, &within)),
                _ => None,
            });
            let covered = blocks.contains(&canonical) || parents(cidr).any(|block| blocks.contains(&block));
            let outside = (!covered).then(|| refuse(cidr, By::Outside));
            let collisions = duplicates(subnet.machines.iter().map(Subject::from).chain(subnet.routes.iter().map(|route| Subject::Prefix(route.to.trunc()))), Subject::Prefix(canonical));
            let routes = subnet.routes.iter().flat_map(|StaticRoute { to, via }| {
                let gateway = match (&network.provider, gateways.get(via)) {
                    (Some(NetworkProvider::Aws { .. } | NetworkProvider::Azure { .. } | NetworkProvider::Google { .. }), Some(membership)) =>
                        (membership.len() != 1 || membership.contains(&canonical)).then(|| unhonored(Subject::Prefix(to.trunc()), Field::Gateway, By::GatewaySubnet, &within)),
                    (Some(NetworkProvider::Aws { .. } | NetworkProvider::Azure { .. } | NetworkProvider::Google { .. }), None) =>
                        Some(Refusal::Unresolved { subject: Subject::Prefix(to.trunc()), names: Subject::from(via), within: Box::new(subject.clone()) }),
                    (Some(NetworkProvider::Digitalocean { .. }) | None, _) =>
                        (!members.contains(via)).then(|| Refusal::Unresolved { subject: subject.clone(), names: Subject::from(via), within: Box::new(Subject::Prefix(canonical)) }),
                };
                [prefix(*to), (to.addr().is_ipv4() != cidr.addr().is_ipv4()).then(|| refuse(*to, By::AddressFamily(cidr))), cidr.contains(to).then(|| refuse(*to, By::Connected(cidr))), gateway]
                    .into_iter()
                    .flatten()
            });
            let nat = subnet.nat.as_ref().into_iter().flat_map(|nat| {
                let target = Subject::Prefix(canonical);
                let refuse_nat = |field, by| unhonored(target.clone(), field, by, &within);
                let possible = match &network.provider {
                    Some(NetworkProvider::Aws { .. }) => nat.size.is_none() && (nat.existing.is_some() || nat.uplink.is_some()),
                    Some(NetworkProvider::Digitalocean { .. }) => nat.existing.is_some() || nat.size.is_some(),
                    Some(NetworkProvider::Azure { .. } | NetworkProvider::Google { .. }) => nat.size.is_none() && nat.uplink.is_none(),
                    None => false,
                };
                let (uplink_host_bits, uplink_subnet) = nat.uplink.map_or((None, None), |uplink| {
                    let uplink_prefix = IpNet::V4(uplink.trunc());
                    (
                        (IpNet::V4(uplink) != uplink_prefix).then(|| refuse_nat(Field::NatUplink, By::HostBits(uplink_prefix))),
                        (uplink_prefix == canonical || !subnets.contains(&uplink_prefix)).then(|| refuse_nat(Field::NatUplink, By::UplinkSubnet)),
                    )
                });
                [
                    cidr.addr().is_ipv6().then(|| refuse_nat(Field::Nat, By::Ipv6Nat)),
                    (!possible).then(|| refuse_nat(Field::Nat, By::Provider)),
                    uplink_host_bits,
                    uplink_subnet,
                    subnet.routes.iter().any(|route| route.to.addr().is_ipv4() && route.to.prefix_len() == 0).then(|| refuse_nat(Field::Nat, By::DefaultRoute)),
                ]
                .into_iter()
                .flatten()
            });
            prefix(cidr).into_iter().chain(outside).chain(unknown).chain(collisions).chain(routes).chain(nat).collect::<Vec<_>>()
        });
        network.blocks.iter().copied().filter_map(prefix).chain(overlaps(&blocks)).chain(overlaps(&subnets)).chain(blocks_twice).chain(subnets_twice).chain(private).collect::<Vec<_>>()
    });
    repeated.chain(networks).chain(peer_faults).chain(duplicate_peers).collect()
}
