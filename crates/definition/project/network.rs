use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use core::str::FromStr;
use core::{fmt, iter};
use std::collections::BTreeMap;

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::Url;

use crate::environment::Environment;
use crate::errors::{InvalidValue, Refusal, Site, listed, repeated};
use crate::machine::{Capacity, Machine, ProviderLocation, ProviderScope};
use crate::names::{Name, VariableName};
use crate::project::index;
use crate::reference::{Id, Kind};
use crate::schema::{Annotation, builder};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::AsRef, derive_more::Display)]
pub struct Endpoint(Url);

impl TryFrom<Url> for Endpoint {
    type Error = InvalidValue;

    fn try_from(url: Url) -> Result<Self, InvalidValue> {
        match url.scheme() {
            "http" | "https" if url.has_host() => Ok(Self(url)),
            _ => Err(InvalidValue::new("an HTTP or HTTPS endpoint with a host", url)),
        }
    }
}

impl FromStr for Endpoint {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, InvalidValue> { Url::parse(text).map_err(|reason| InvalidValue::new(format!("an absolute URI ({reason})"), text)).and_then(Self::try_from) }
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
    let list = Site::from(&environment.id).key("networks");
    let machines = &index(environment.machines.iter().map(|machine| (&machine.id, machine)));
    let topology = &index(environment.networks.iter().map(|network| (&network.name, network)));
    let peered = environment.networks.iter().enumerate().flat_map(|(position, network)| {
        let peers = list.index(position).key("peers");
        network.peers.iter().enumerate().map(move |(index, peer)| (((&network.name).min(peer), (&network.name).max(peer)), peers.index(index)))
    });
    let peered = repeated(peered, |(network, peer)| format!("the peering of `{network}` and `{peer}` is stated more than once"));
    let networks = environment.networks.iter().enumerate().flat_map(|(position, network)| {
        let root = list.index(position);
        let provider = network.provider.as_ref();
        let filtered = provider.is_some_and(|provider| provider.existing().is_none() && !matches!(provider, Provider::Digitalocean { .. }));
        let unfiltered = (!filtered && !network.operators.is_empty()).then(|| root.key("operators").refuse("restricting SSH needs a network this environment creates at AWS, Azure or Google Cloud"));
        let ranges = |field: &str, ranges: &[IpNet]| ranges.iter().enumerate().map(|(index, &range)| (range, root.key(field).index(index))).collect_vec();
        let (blocks, operators) = (ranges("blocks", network.blocks.as_ref()), ranges("operators", &network.operators));
        let subnets = network.subnets.iter().enumerate().map(|(index, subnet)| (subnet.cidr, root.key("subnets").index(index).key("cidr"))).collect_vec();
        let spelled = [&blocks, &operators, &subnets].into_iter().flatten().filter_map(|(range, at)| canonical(*range, at)).collect_vec();
        let peers = network.peers.iter().unique().enumerate().flat_map(|(index, peer)| {
            let at = root.key("peers").index(index);
            peer_faults(network, peer, topology).into_iter().map(move |reason| at.clone().refuse(reason)).collect_vec()
        });
        let members = network.subnets.iter().enumerate().flat_map(|(index, subnet)| check_subnet(network, subnet, &root.key("subnets").index(index), machines));
        unfiltered.into_iter().chain(spelled).chain(disjoint(&blocks)).chain(disjoint(&subnets)).chain(peers).chain(members).collect_vec()
    });
    listed(&list, environment.networks.iter().map(|network| &network.name)).into_iter().chain(networks).chain(peered).collect()
}

fn canonical(range: IpNet, at: &Site) -> Option<Refusal> { (range != range.trunc()).then(|| at.clone().refuse(format!("`{range}` has host bits set. Use `{}`", range.trunc()))) }

fn disjoint(ranges: &[(IpNet, Site)]) -> impl Iterator<Item = Refusal> {
    ranges.iter().enumerate().filter_map(|(index, (range, at))| {
        let holds = |&(position, (other, _)): &(usize, &(IpNet, Site))| other.trunc().contains(&range.trunc()) && (other.prefix_len(), position) < (range.prefix_len(), index);
        let (_, (outer, related)) = ranges.iter().enumerate().find(holds)?;
        Some(Refusal { related: Box::new([related.clone()]), ..at.clone().refuse(format!("`{range}` overlaps `{outer}`")) })
    })
}

fn peer_faults(network: &Vpc, peer: &Name, topology: &BTreeMap<&Name, Option<&Vpc>>) -> Vec<String> {
    let remote = match topology.get(peer) {
        _ if network.name == *peer => return vec!["a network cannot peer with itself".to_owned()],
        None => return vec![format!("no network is named `{peer}`")],
        Some(None) => return Vec::new(),
        Some(Some(remote)) => remote,
    };
    let compatible = match (&network.provider, &remote.provider) {
        (Some(Provider::Aws { .. }), Some(Provider::Aws { .. })) | (Some(Provider::Azure { .. }), Some(Provider::Azure { .. })) | (Some(Provider::Google { .. }), Some(Provider::Google { .. })) =>
            true,
        (Some(left @ Provider::Digitalocean { .. }), Some(right @ Provider::Digitalocean { .. })) => left.credential_scope() == right.credential_scope(),
        _ => false,
    };
    let overlaps = network.blocks.iter().cartesian_product(&remote.blocks).filter(|(local, other)| local.contains(*other) || other.contains(*local));
    iter::chain((!compatible).then(|| format!("the providers of `{}` and `{peer}` do not peer", network.name)), overlaps.map(|(local, other)| format!("`{local}` overlaps `{other}` of `{peer}`")))
        .collect()
}

fn check_subnet(network: &Vpc, subnet: &Subnet, root: &Site, machines: &BTreeMap<&Id<{ Kind::Machine }>, Option<&Machine>>) -> Vec<Refusal> {
    let Subnet { cidr, machines: members, routes, nat, .. } = subnet;
    let provider = network.provider.as_ref();
    let covered = network.blocks.iter().any(|block| block.trunc().contains(&cidr.trunc()));
    let outside = (!covered).then(|| root.key("cidr").refuse(format!("`{cidr}` is outside the blocks of `{}`", network.name)));
    let unknown = members.iter().enumerate().filter_map(|(index, id)| {
        let reason = match machines.get(id) {
            None => format!("`{id}` is not declared"),
            Some(Some(machine)) if provider.is_some_and(|provider| !provider.hosts(&machine.capacity)) => format!("`{id}` is at another provider, account or region than `{}`", network.name),
            Some(_) => return None,
        };
        Some(root.key("machines").index(index).refuse(reason))
    });
    let destinations = root.key("routes");
    let routed = routes.iter().enumerate().flat_map(|(index, StaticRoute { to, via })| {
        let at = destinations.index(index);
        let holders = || network.subnets.iter().filter(|held| held.machines.contains(via)).map(|held| held.cidr.trunc()).unique();
        let gateway = match provider {
            Some(Provider::Aws { .. } | Provider::Azure { .. } | Provider::Google { .. }) if !holders().exactly_one().is_ok_and(|held| held != cidr.trunc()) =>
                Some(format!("`{via}` must belong to exactly one other subnet of `{}`", network.name)),
            Some(Provider::Digitalocean { .. }) | None if !members.contains(via) => Some(format!("`{via}` must belong to the subnet it routes for")),
            _ => None,
        };
        let family = (to.addr().is_ipv4() != cidr.addr().is_ipv4()).then(|| format!("`{to}` has another address family than `{cidr}`"));
        let connected = cidr.contains(to).then(|| format!("`{to}` overrides the connected route of `{cidr}`"));
        let faults = iter::chain(family, connected).map(|reason| at.key("to").refuse(reason));
        faults.chain(gateway.map(|reason| at.key("via").refuse(reason))).chain(canonical(*to, &at.key("to"))).collect_vec()
    });
    let translated = nat.iter().flat_map(|nat| {
        let at = root.key("nat");
        let possible = match provider {
            Some(Provider::Aws { .. }) => nat.size.is_none() && (nat.existing.is_some() || nat.uplink.is_some()),
            Some(Provider::Digitalocean { .. }) => nat.existing.is_some() || nat.size.is_some(),
            Some(Provider::Azure { .. } | Provider::Google { .. }) => nat.size.is_none() && nat.uplink.is_none(),
            None => false,
        };
        let uplink = nat.uplink.map(IpNet::V4);
        let foreign = |range: IpNet| range.trunc() == cidr.trunc() || network.subnets.iter().all(|held| held.cidr.trunc() != range.trunc());
        [
            cidr.addr().is_ipv6().then(|| at.clone().refuse("a NAT gateway needs an IPv4 subnet")),
            (!possible).then(|| at.clone().refuse("the network's provider takes no NAT gateway with these options")),
            uplink.and_then(|uplink| canonical(uplink, &at.key("uplink"))),
            uplink.filter(|&uplink| foreign(uplink)).map(|uplink| at.key("uplink").refuse(format!("`{uplink}` is no other subnet of `{}`", network.name))),
            routes.iter().any(|route| route.to.addr().is_ipv4() && route.to.prefix_len() == 0).then(|| at.clone().refuse("the subnet's own default route conflicts with a NAT gateway")),
        ]
        .into_iter()
        .flatten()
        .collect_vec()
    });
    let destinations_twice = repeated(routes.iter().enumerate().map(|(index, route)| (route.to.trunc(), destinations.index(index))), |to| format!("`{to}` is routed more than once"));
    outside.into_iter().chain(unknown).chain(listed(&root.key("machines"), members)).chain(destinations_twice).chain(routed).chain(translated).collect()
}
