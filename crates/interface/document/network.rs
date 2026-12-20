use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::{IpNet, Ipv4Net};
use nonempty_collections::{NEBTreeSet, NEVec};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::definition::{duplicates, unhonored};
use crate::machine::{ProviderLocation, ProviderScope};
use crate::contract::{Role, builder};
use crate::environment::Environment;
use crate::error::{By, Field, Refusal, Subject};
use crate::identity::{Id, Kind};
use crate::machine::Capacity;
use crate::names::{Name, VariableName};
use crate::provider::{aws, azure, digitalocean, google, tailscale};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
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
        endpoint: url::Url,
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
#[schemars(transform = Role::Builder { name: "vpc", module: "zirbana", positional: vec!["name", "blocks"] })]
pub struct VirtualNetwork {
    pub name: Name,
    #[schemars(with = "Vec<IpNet>", length(min = 1), description = "Disjoint IPv4 or IPv6 CIDR blocks in this routing domain.")]
    pub blocks: NEVec<IpNet>,
    #[serde(default)]
    pub subnets: Vec<Subnet>,
    #[schemars(description = "Other networks in this environment with an explicit peering relationship. One declaration owns each pair.")]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<Name>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<NetworkProvider>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "The provider, account and location of a private network. Supply an existing network ID to adopt it.")]
pub enum NetworkProvider {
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

impl NetworkProvider {
    #[must_use]
    pub const fn credential(&self) -> &'static [&'static [&'static str]] {
        match self {
            Self::Aws { .. } => aws::CREDENTIAL,
            Self::Azure { .. } => azure::CREDENTIAL,
            Self::Digitalocean { .. } => digitalocean::CREDENTIAL,
            Self::Google { .. } => google::CREDENTIAL,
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
                    (Self::Azure { subscription, region, .. }, ProviderLocation::Azure { subscription: owner, region: machine, .. }) => subscription == owner && region.eq_ignore_ascii_case(machine),
                    (Self::Digitalocean { region, .. }, ProviderLocation::Digitalocean { region: machine }) => machine == Some(region.as_str()),
                    (Self::Google { project, .. }, ProviderLocation::Google { project: owner, .. }) => project == owner,
                    _ => false,
                }
        })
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
    let machines = environment.machines.iter().map(|machine| &machine.id).collect::<BTreeSet<_>>();
    let names = environment.networks.iter().map(|network| Subject::Network(network.name.clone()));
    let repeated = duplicates(names, within.clone());
    let topology = environment.networks.iter().map(|network| (&network.name, network)).collect::<BTreeMap<_, _>>();
    let links = environment.networks.iter().flat_map(|network| network.peers.iter().map(move |peer| (network, peer)));
    let peer_faults = links.clone().flat_map(|(network, peer)| {
        let subject = Subject::Network(network.name.clone());
        let refused = |by| unhonored(subject.clone(), Field::On, by, &within);
        let Some(remote) = topology.get(peer).filter(|_| network.name != *peer) else {
            return vec![Refusal::Unresolved { subject, names: Subject::Network(peer.clone()), within: Box::new(within.clone()) }];
        };
        let compatible = match (&network.provider, &remote.provider) {
            (Some(NetworkProvider::Aws { .. }), Some(NetworkProvider::Aws { .. }))
            | (Some(NetworkProvider::Azure { .. }), Some(NetworkProvider::Azure { .. }))
            | (Some(NetworkProvider::Google { .. }), Some(NetworkProvider::Google { .. })) => true,
            (Some(left @ NetworkProvider::Digitalocean { .. }), Some(right @ NetworkProvider::Digitalocean { .. })) => left.credential_scope() == right.credential_scope(),
            _ => false,
        };
        let overlap = network.blocks.iter().flat_map(|local| remote.blocks.iter().filter(move |remote| local.contains(*remote) || remote.contains(local)).map(|remote| refused(By::Overlap(*remote))));
        (!compatible).then(|| refused(By::Provider)).into_iter().chain(overlap).collect::<Vec<_>>()
    });
    let peers = crate::error::grouped::<_, _, Vec<_>>(links.map(|(network, peer)| {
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
        let gateways = crate::error::grouped::<_, _, BTreeSet<_>>(network.subnets.iter().flat_map(|subnet| subnet.machines.iter().map(move |machine| (machine, [subnet.cidr]))));
        let parents = |range: IpNet| iter::successors(range.supernet(), IpNet::supernet);
        let overlaps = |ranges: &BTreeSet<IpNet>| ranges.iter().filter_map(|&range| parents(range).find(|net| ranges.contains(net)).map(|outer| refuse(range, By::Overlap(outer)))).collect::<Vec<_>>();
        let blocks_twice = duplicates(network.blocks.iter().copied().map(Subject::Prefix), subject.clone());
        let subnets_twice = duplicates(network.subnets.iter().map(|subnet| Subject::Prefix(subnet.cidr)), subject.clone());
        let private = network.subnets.iter().flat_map(|subnet| {
            let cidr = subnet.cidr;
            let members = subnet.machines.iter().collect::<BTreeSet<_>>();
            let unknown = members.difference(&machines).map(|&id| Refusal::Unresolved { subject: subject.clone(), names: Subject::from(id), within: Box::new(within.clone()) });
            let covered = blocks.contains(&cidr.trunc()) || parents(cidr).any(|block| blocks.contains(&block));
            let outside = (!covered).then(|| refuse(cidr, By::Outside));
            let collisions = duplicates(subnet.machines.iter().map(Subject::from).chain(subnet.routes.iter().map(|route| Subject::Prefix(route.to))), Subject::Prefix(cidr));
            let routes = subnet.routes.iter().flat_map(|StaticRoute { to, via }| {
                let missing = match network.provider {
                    Some(NetworkProvider::Aws { .. } | NetworkProvider::Azure { .. } | NetworkProvider::Google { .. }) =>
                        (!gateways.get(via).is_some_and(|subnets| subnets.len() == 1 && !subnets.contains(&cidr))).then(|| subject.clone()),
                    Some(NetworkProvider::Digitalocean { .. }) | None => (!members.contains(via)).then_some(Subject::Prefix(cidr)),
                };
                [
                    prefix(*to),
                    (to.addr().is_ipv4() != cidr.addr().is_ipv4()).then(|| refuse(*to, By::AddressFamily(cidr))),
                    cidr.contains(to).then(|| refuse(*to, By::Connected(cidr))),
                    missing.map(|within| Refusal::Unresolved { subject: subject.clone(), names: Subject::from(via), within: Box::new(within) }),
                ]
                .into_iter()
                .flatten()
            });
            let nat = subnet.nat.as_ref().and_then(|nat| {
                let possible = match &network.provider {
                    Some(NetworkProvider::Aws { .. }) => nat.size.is_none() && (nat.existing.is_some() || nat.uplink.is_some()),
                    Some(NetworkProvider::Digitalocean { .. }) => nat.existing.is_some() || nat.size.is_some(),
                    Some(NetworkProvider::Azure { .. } | NetworkProvider::Google { .. }) => nat.size.is_none() && nat.uplink.is_none(),
                    None => false,
                };
                let valid_uplink = nat.uplink.is_none_or(|uplink| IpNet::V4(uplink) != cidr && subnets.contains(&IpNet::V4(uplink)));
                let duplicate_default = subnet.routes.iter().any(|route| route.to.prefix_len() == 0);
                (cidr.addr().is_ipv6() || !possible || !valid_uplink || duplicate_default).then(|| refuse(cidr, By::Provider))
            });
            prefix(cidr).into_iter().chain(outside).chain(unknown).chain(collisions).chain(routes).chain(nat).collect::<Vec<_>>()
        });
        network.blocks.iter().copied().filter_map(prefix).chain(overlaps(&blocks)).chain(overlaps(&subnets)).chain(blocks_twice).chain(subnets_twice).chain(private).collect::<Vec<_>>()
    });
    repeated.chain(networks).chain(peer_faults).chain(duplicate_peers).collect()
}
