use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use core::str::FromStr;
use core::{fmt, iter};
use std::collections::BTreeSet;

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::Url;

use crate::environment::Environment;
use crate::errors::{By, Field, Refusal, Rule, Subject};
use crate::machine::{Capacity, ProviderLocation, ProviderScope};
use crate::names::{Name, VariableName};
use crate::project::{Index, Lookup, duplicates};
use crate::reference::{Id, Kind};
use crate::schema::{Annotation, builder};

// --- [TYPES] ---------------------------------------------------------------------------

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

// --- [CLOUD_NETWORKS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "vpc", module: "zirbana", positional: vec!["name", "blocks"] })]
#[schemars(rename = "VirtualNetwork")]
pub struct Vpc {
    pub name: Name,
    #[schemars(with = "Vec<IpNet>", length(min = 1), description = "Disjoint IPv4 or IPv6 CIDR blocks in this routing domain.")]
    pub blocks: NEVec<IpNet>,
    #[serde(default)]
    pub subnets: Vec<Subnet>,
    #[schemars(description = "Other networks in this environment with an explicit peering relationship. One declaration owns each pair.")]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<Name>,
    #[schemars(description = "Ranges that reach SSH on machines of a network this environment creates: the address of the computer applying unless stated.")]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operators: Vec<IpNet>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "The provider, account and location of a private network. Supply an existing network ID to adopt it.")]
#[schemars(rename = "NetworkProvider")]
pub enum Provider {
    #[serde(rename = "aws.vpc", rename_all = "camelCase")]
    #[schemars(transform = builder(&["region"]))]
    Aws {
        region: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        existing: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        credential: Option<VariableName>,
    },
    #[serde(rename = "azure.virtualNetwork", rename_all = "camelCase")]
    #[schemars(transform = builder(&["subscription", "resourceGroup", "region"]))]
    Azure {
        subscription: String,
        resource_group: String,
        region: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        existing: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        credential: Option<VariableName>,
    },
    #[serde(rename = "digitalocean.vpc", rename_all = "camelCase")]
    #[schemars(transform = builder(&["region"]))]
    Digitalocean {
        region: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        existing: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        credential: Option<VariableName>,
    },
    #[serde(rename = "google.vpc", rename_all = "camelCase")]
    #[schemars(transform = builder(&["project"]))]
    Google {
        project: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        existing: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        credential: Option<VariableName>,
    },
}

impl Provider {
    #[must_use]
    pub fn existing(&self) -> Option<&str> {
        match self {
            Self::Aws { existing, .. } | Self::Azure { existing, .. } | Self::Digitalocean { existing, .. } | Self::Google { existing, .. } => existing.as_deref(),
        }
    }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Aws { credential, .. } | Self::Azure { credential, .. } | Self::Digitalocean { credential, .. } | Self::Google { credential, .. } => credential.as_ref(),
        }
    }

    #[must_use]
    pub fn hosts(&self, capacity: &Capacity) -> bool {
        capacity.provider_scope().is_some_and(|ProviderScope { credential, location }| {
            self.credential_scope() == credential
                && match (self, location) {
                    (Self::Aws { region, .. }, ProviderLocation::Aws { region: machine, .. }) => region == machine,
                    (Self::Azure { subscription, region, .. }, ProviderLocation::Azure { subscription: owner, region: machine, .. }) =>
                        subscription.eq_ignore_ascii_case(owner) && region.eq_ignore_ascii_case(machine),
                    (Self::Digitalocean { region, .. }, ProviderLocation::Digitalocean { region: machine }) => machine == Some(region.as_str()),
                    (Self::Google { project, .. }, ProviderLocation::Google { project: owner, .. }) => project == owner,
                    _ => false,
                }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "subnet", module: "zirbana", positional: vec!["cidr"] })]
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
#[schemars(transform = Annotation::Builder { name: "staticRoute", module: "zirbana", positional: vec!["to", "via"] })]
pub struct StaticRoute {
    pub to: IpNet,
    #[schemars(description = "The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet.")]
    pub via: Id<{ Kind::Machine }>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "nat", module: "zirbana", positional: vec![] })]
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

// --- [MESH_NETWORKS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "Private access over an existing overlay. Independent of cloud and container networking.")]
#[schemars(rename = "Network")]
pub enum Mesh {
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

impl Mesh {
    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Tailscale { credential, .. } | Self::Netbird { credential, .. } => credential.as_ref(),
        }
    }
}

impl fmt::Display for Mesh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tailscale { tailnet, .. } => write!(f, "Tailscale {tailnet}"),
            Self::Netbird { endpoint, .. } => write!(f, "NetBird {}", endpoint.origin().ascii_serialization()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check(environment: &Environment) -> Vec<Refusal> {
    let within = Subject::from(&environment.id);
    let machines = Index::new(environment.machines.iter().map(|machine| (&machine.id, machine)));
    let names = environment.networks.iter().map(|network| Subject::Network(network.name.clone()));
    let repeated = duplicates(names, within.clone());
    let topology = Index::new(environment.networks.iter().map(|network| (&network.name, network)));
    let links = environment.networks.iter().flat_map(|network| network.peers.iter().map(move |peer| (network, peer)));
    let peer_faults = environment.networks.iter().flat_map(|network| {
        let subject = Subject::Network(network.name.clone());
        let refused = |by| Refusal::unhonored(subject.clone(), Field::On, by, &within);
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
                    (Some(Provider::Aws { .. }), Some(Provider::Aws { .. }))
                    | (Some(Provider::Azure { .. }), Some(Provider::Azure { .. }))
                    | (Some(Provider::Google { .. }), Some(Provider::Google { .. })) => true,
                    (Some(left @ Provider::Digitalocean { .. }), Some(right @ Provider::Digitalocean { .. })) => left.credential_scope() == right.credential_scope(),
                    _ => false,
                };
                let overlap =
                    network.blocks.iter().flat_map(|local| remote.blocks.iter().filter(move |other| local.contains(*other) || other.contains(local)).map(|other| refused(By::Overlap(*other))));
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
        let refuse = |range, by| Refusal::unhonored(subject.clone(), Field::Prefix(range), by, &within);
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
                    Some(Refusal::unhonored(Subject::from(id), Field::Prefix(cidr), By::NetworkMember, &within)),
                _ => None,
            });
            let covered = blocks.contains(&canonical) || parents(cidr).any(|block| blocks.contains(&block));
            let outside = (!covered).then(|| refuse(cidr, By::Outside));
            let collisions = duplicates(subnet.machines.iter().map(Subject::from).chain(subnet.routes.iter().map(|route| Subject::Prefix(route.to.trunc()))), Subject::Prefix(canonical));
            let routes = subnet.routes.iter().flat_map(|StaticRoute { to, via }| {
                let gateway = match (&network.provider, gateways.get(via)) {
                    (Some(Provider::Aws { .. } | Provider::Azure { .. } | Provider::Google { .. }), Some(membership)) =>
                        (membership.len() != 1 || membership.contains(&canonical)).then(|| Refusal::unhonored(Subject::Prefix(to.trunc()), Field::Gateway, By::GatewaySubnet, &within)),
                    (Some(Provider::Aws { .. } | Provider::Azure { .. } | Provider::Google { .. }), None) =>
                        Some(Refusal::Unresolved { subject: Subject::Prefix(to.trunc()), names: Subject::from(via), within: Box::new(subject.clone()) }),
                    (Some(Provider::Digitalocean { .. }) | None, _) =>
                        (!members.contains(via)).then(|| Refusal::Unresolved { subject: subject.clone(), names: Subject::from(via), within: Box::new(Subject::Prefix(canonical)) }),
                };
                [prefix(*to), (to.addr().is_ipv4() != cidr.addr().is_ipv4()).then(|| refuse(*to, By::AddressFamily(cidr))), cidr.contains(to).then(|| refuse(*to, By::Connected(cidr))), gateway]
                    .into_iter()
                    .flatten()
            });
            let nat = subnet.nat.as_ref().into_iter().flat_map(|nat| {
                let target = Subject::Prefix(canonical);
                let refuse_nat = |field, by| Refusal::unhonored(target.clone(), field, by, &within);
                let possible = match &network.provider {
                    Some(Provider::Aws { .. }) => nat.size.is_none() && (nat.existing.is_some() || nat.uplink.is_some()),
                    Some(Provider::Digitalocean { .. }) => nat.existing.is_some() || nat.size.is_some(),
                    Some(Provider::Azure { .. } | Provider::Google { .. }) => nat.size.is_none() && nat.uplink.is_none(),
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
        let filters = network.provider.as_ref().is_some_and(|provider| provider.existing().is_none() && !matches!(provider, Provider::Digitalocean { .. }));
        let unfiltered = (!filters && !network.operators.is_empty()).then(|| Refusal::unhonored(subject.clone(), Field::Operators, By::Unfiltered, &within));
        network
            .blocks
            .iter()
            .chain(&network.operators)
            .copied()
            .filter_map(prefix)
            .chain(unfiltered)
            .chain(overlaps(&blocks))
            .chain(overlaps(&subnets))
            .chain(blocks_twice)
            .chain(subnets_twice)
            .chain(private)
            .collect::<Vec<_>>()
    });
    repeated.chain(networks).chain(peer_faults).chain(duplicate_peers).collect()
}
