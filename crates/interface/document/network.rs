use core::net::IpAddr;
use core::{fmt, iter};
use std::collections::BTreeSet;

use ipnet::IpNet;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::decode::{duplicates, unhonored};
use crate::{By, Environment, Field, Id, Kind, Name, Refusal, Role, Subject, builder, tailscale};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "Private access over an existing overlay. Independent of cloud and container networking.")]
pub enum Network {
    #[serde(rename = "tailscale.tailnet")]
    #[schemars(transform = builder(&["tailnet"]))]
    Tailscale { tailnet: String },
    #[serde(rename = "netbird.network")]
    #[schemars(transform = builder(&["endpoint"]))]
    Netbird {
        #[schemars(with = "String", description = "Management API root, including its API path. Hosted and self-managed endpoints use the same contract.")]
        endpoint: url::Url,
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
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tailscale { tailnet } => write!(f, "Tailscale {tailnet}"),
            Self::Netbird { endpoint } => write!(f, "NetBird {}", endpoint.origin().ascii_serialization()),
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
}

impl Subnet {
    #[must_use]
    pub fn gateway(&self, address: IpAddr) -> Option<&Id<{ Kind::Machine }>> {
        let routes = self.routes.iter().filter(|route| route.to.contains(&address));
        routes.max_by_key(|route| route.to.prefix_len()).filter(|_| !self.cidr.contains(&address)).map(|route| &route.via)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "staticRoute", module: "zirbana", positional: vec!["to", "via"] })]
pub struct StaticRoute {
    pub to: IpNet,
    #[schemars(description = "The next hop, a machine attached to this subnet.")]
    pub via: Id<{ Kind::Machine }>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn broken(environment: &Environment) -> Vec<Refusal> {
    let within = Subject::from(&environment.id);
    let machines = environment.machines.iter().map(|machine| &machine.id).collect::<BTreeSet<_>>();
    let names = environment.networks.iter().map(|network| Subject::Network(network.name.clone()));
    let repeated = duplicates(names, within.clone());
    let networks = environment.networks.iter().flat_map(|network| {
        let subject = Subject::Network(network.name.clone());
        let refuse = |range, by| unhonored(subject.clone(), Field::Prefix(range), by, &within);
        let prefix = |range: IpNet| (range != range.trunc()).then(|| refuse(range, By::HostBits(range.trunc())));
        let blocks = network.blocks.iter().map(IpNet::trunc).collect::<BTreeSet<_>>();
        let subnets = network.subnets.iter().map(|subnet| subnet.cidr.trunc()).collect::<BTreeSet<_>>();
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
                [
                    prefix(*to),
                    (to.addr().is_ipv4() != cidr.addr().is_ipv4()).then(|| refuse(*to, By::AddressFamily(cidr))),
                    cidr.contains(to).then(|| refuse(*to, By::Connected(cidr))),
                    (!members.contains(via)).then(|| Refusal::Unresolved { subject: subject.clone(), names: Subject::from(via), within: Box::new(Subject::Prefix(cidr)) }),
                ]
                .into_iter()
                .flatten()
            });
            prefix(cidr).into_iter().chain(outside).chain(unknown).chain(collisions).chain(routes).collect::<Vec<_>>()
        });
        network.blocks.iter().copied().filter_map(prefix).chain(overlaps(&blocks)).chain(overlaps(&subnets)).chain(blocks_twice).chain(subnets_twice).chain(private).collect::<Vec<_>>()
    });
    repeated.chain(networks).collect()
}
