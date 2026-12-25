use core::mem::discriminant;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use core::str::FromStr;
use std::collections::BTreeMap;

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::Url;

use crate::app::App;
use crate::environment::Environment;
use crate::errors::{InvalidValue, Refusal, Site, listed, repeated};
use crate::machine::{Capacity, Machine, ProviderLocation, ProviderScope};
use crate::names::VariableName;
use crate::project::index;
use crate::reference::{Id, Kind, Origin, ResourceOptions};
use crate::route::Ingress;
use crate::schema::{builder, record};

// --- [VALUES] --------------------------------------------------------------------------

pub const INTERNET: [IpNet; 2] = [IpNet::new_assert(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0), IpNet::new_assert(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::AsRef, derive_more::Display)]
#[schemars(with = "Url")]
pub struct Endpoint(Url);

impl FromStr for Endpoint {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, InvalidValue> {
        let url = Url::parse(text).map_err(|reason| InvalidValue::new(format!("an absolute URI ({reason})"), text))?;
        (matches!(url.scheme(), "http" | "https") && url.has_host()).then_some(Self(url)).ok_or_else(|| InvalidValue::new("an HTTP or HTTPS endpoint with a host", text))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::AsRef, derive_more::Display)]
#[schemars(with = "Url")]
pub struct HttpsEndpoint(Url);

impl FromStr for HttpsEndpoint {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, InvalidValue> {
        let Endpoint(url) = text.parse()?;
        (url.scheme() == "https").then_some(Self(url)).ok_or_else(|| InvalidValue::new("an HTTPS endpoint with a host", text))
    }
}

// --- [CLOUD_NETWORKS]

#[record]
#[schemars(description = "Private address space with its subnets and routes.", transform = builder(&["id", "blocks"]))]
pub struct Vpc {
    pub id: Id<{ Kind::Network }>,
    #[schemars(with = "Vec<IpNet>", length(min = 1), description = "Nonoverlapping IPv4 or IPv6 CIDR blocks for the network.")]
    pub blocks: NEVec<IpNet>,
    pub subnets: Vec<Subnet> = Vec::new(),
    #[schemars(description = "Other networks in this environment to peer with. Declare each peering once.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<Id<{ Kind::Network }>> = Vec::new(),
    #[schemars(description = "Source CIDRs for public SSH on a virtual network this environment creates. Required when a machine in the network exposes SSH.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub operators: Vec<IpNet> = Vec::new(),
    pub provider: Option<Provider> = None,
    #[serde(flatten)]
    pub origin: Origin,
    #[serde(flatten)]
    pub options: ResourceOptions,
}

impl Vpc {
    pub(crate) fn contains(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.subnets.iter().any(|subnet| subnet.machines.contains(machine)) }

    pub fn ingress_ports(&self, ingress: Option<&Ingress>) -> impl Iterator<Item = u16> + Clone + use<> {
        ingress.filter(|gateway| self.contains(&gateway.machine)).map(Ingress::ports).into_iter().flatten()
    }
}

#[record]
#[serde(rename_all_fields = "camelCase")]
#[schemars(rename = "NetworkProvider", description = "Cloud provider, account, and location of the private network.")]
pub enum Provider {
    #[serde(rename = "aws.vpc")]
    #[schemars(transform = builder(&["region"]))]
    Aws { region: String, credential: Option<VariableName> },
    #[serde(rename = "azure.virtualNetwork")]
    #[schemars(transform = builder(&["subscription", "resourceGroup", "region"]))]
    Azure { subscription: String, resource_group: String, region: String, credential: Option<VariableName> },
    #[serde(rename = "digitalocean.vpc")]
    #[schemars(transform = builder(&["region"]))]
    Digitalocean { region: String, credential: Option<VariableName> },
    #[serde(rename = "google.vpc")]
    #[schemars(transform = builder(&["project"]))]
    Google { project: String, credential: Option<VariableName> },
}

impl Provider {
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

#[record]
#[schemars(transform = builder(&["cidr"]))]
pub struct Subnet {
    pub cidr: IpNet,
    pub machines: Vec<Id<{ Kind::Machine }>> = Vec::new(),
    pub routes: Vec<StaticRoute> = Vec::new(),
    #[schemars(description = "Provider availability zone or region for this subnet.")]
    pub location: Option<String> = None,
    #[schemars(description = "DigitalOcean NAT gateway for outbound traffic from this IPv4 subnet.")]
    pub nat: Option<Nat> = None,
    #[serde(flatten)]
    pub origin: Origin,
    #[serde(flatten)]
    pub options: ResourceOptions,
}

impl Subnet {
    #[must_use]
    pub fn gateway(&self, address: IpAddr) -> Option<&Id<{ Kind::Machine }>> {
        (!self.cidr.contains(&address)).then(|| self.routes.iter().filter(|route| route.to.contains(&address)).max_by_key(|route| route.to.prefix_len())).flatten().map(|route| &route.via)
    }
}

#[record]
#[schemars(transform = builder(&["to", "via"]))]
pub struct StaticRoute {
    pub to: IpNet,
    #[schemars(description = "The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet.")]
    pub via: Id<{ Kind::Machine }>,
}

#[record]
#[schemars(transform = builder(&[]))]
pub struct Nat {
    #[schemars(description = "DigitalOcean NAT gateway size. Required when creating a gateway.")]
    pub size: Option<NonZero<u64>> = None,
    #[schemars(description = "An allocated, unassigned public IPv4 address from the provider account.")]
    pub address: Option<Ipv4Addr> = None,
    #[serde(flatten)]
    pub origin: Origin,
    #[serde(flatten)]
    pub options: ResourceOptions,
}

// --- [MESH_NETWORKS]

#[record(derive_more::Display)]
#[schemars(description = "Private connectivity over an existing overlay network.")]
pub enum Mesh {
    #[serde(rename = "tailscale.tailnet")]
    #[schemars(transform = builder(&["tailnet"]))]
    #[display("Tailscale {tailnet}")]
    Tailscale { tailnet: String, credential: Option<VariableName> },
    #[serde(rename = "netbird.network")]
    #[schemars(transform = builder(&["endpoint"]))]
    #[display("NetBird {}", endpoint.as_ref().origin().ascii_serialization())]
    Netbird {
        #[schemars(description = "Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract.")]
        endpoint: HttpsEndpoint,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn check_operators(root: &Site, environment: &Environment, ingress: Option<&Ingress>) -> Vec<Refusal> {
    let refused = root.rows("networks", &environment.networks).flat_map(|(at, network)| {
        let managed = network.provider.is_some() && network.origin == Origin::Create;
        let public = network.ingress_ports(ingress);
        let refuse = |reason: &str| vec![at.key("operators").refuse(reason)];
        match (managed, network.operators.as_slice()) {
            (false, [_, ..]) => refuse("public SSH ranges require a provider network this environment creates"),
            (true, []) if environment.public_ssh_ports(network).next().is_some() => refuse("a machine in this network exposes SSH. State the source ranges that reach it"),
            (true, [_, ..]) if public.clone().next().is_some() && IpNet::aggregate(&network.operators) != INTERNET => {
                let exposed = environment.public_ssh(network).filter(|(_, port)| public.clone().contains(&port.get()));
                let refused = exposed.map(|(machine, port)| {
                    let reason = format!("public ingress opens TCP port {port} to every address on `{}`, beyond the declared SSH operator ranges", network.id);
                    Site::from(&machine.id).keys(&["connection", "port"]).refuse(reason)
                });
                refused.collect()
            }
            _ => Vec::new(),
        }
    });
    refused.collect()
}

pub(crate) fn check(root: &Site, environment: &Environment, apps: &[App]) -> Vec<Refusal> {
    let networks = root.rows("networks", &environment.networks);
    let topology = &index(environment.networks.iter().map(|network| (&network.id, network)));
    let peered = networks.clone().flat_map(|(at, network)| at.rows("peers", &network.peers).map(|(at, peer)| (((&network.id).min(peer), (&network.id).max(peer)), at)));
    let peered = repeated(peered, |(network, peer)| format!("the peering of `{network}` and `{peer}` is stated more than once"));
    let ingress = environment.ingress.as_ref().and_then(|_| environment.public_ingress(environment.addressed_routes(apps).0.iter().map(|(_, route)| route)));
    let networks = networks.flat_map(|(at, network)| {
        let blocks = at.rows("blocks", &network.blocks).collect_vec();
        let subnets = at.rows("subnets", &network.subnets).map(|(at, subnet)| (at.key("cidr"), &subnet.cidr)).collect_vec();
        let spelled = at.rows("operators", &network.operators).chain(blocks.iter().chain(&subnets).cloned()).filter_map(|(at, range)| canonical(at, *range));
        let peers = at.rows("peers", &network.peers).unique_by(|&(_, peer)| peer);
        let peers = peers.flat_map(|(place, peer)| peer_faults(network, peer, topology).into_iter().map(move |reason| place.clone().refuse(reason)));
        let unowned = (network.provider.is_none() && network.origin != Origin::Create).then(|| at.key("provider").refuse("a native network ID needs the provider that issued it"));
        let members = at.rows("subnets", &network.subnets).flat_map(|(at, subnet)| check_subnet(environment, network, subnet, &at));
        unowned.into_iter().chain(spelled).chain(disjoint(&blocks)).chain(disjoint(&subnets)).chain(peers).chain(members).collect_vec()
    });
    check_operators(root, environment, ingress).into_iter().chain(networks).chain(peered).collect()
}

fn canonical(at: Site, range: IpNet) -> Option<Refusal> { (range != range.trunc()).then(|| at.refuse(format!("`{range}` has host bits set. Use `{}`", range.trunc()))) }

fn disjoint(ranges: &[(Site, &IpNet)]) -> impl Iterator<Item = Refusal> {
    ranges.iter().enumerate().filter_map(|(index, (at, range))| {
        let holds = |&(position, (_, other)): &(usize, &(Site, &IpNet))| other.trunc().contains(&range.trunc()) && (other.prefix_len(), position) < (range.prefix_len(), index);
        let (_, (related, outer)) = ranges.iter().enumerate().find(holds)?;
        Some(Refusal { related: Box::new([related.clone()]), ..at.clone().refuse(format!("`{range}` overlaps `{outer}`")) })
    })
}

fn peer_faults(network: &Vpc, peer: &Id<{ Kind::Network }>, topology: &BTreeMap<&Id<{ Kind::Network }>, Option<&Vpc>>) -> Vec<String> {
    let remote = match topology.get(peer) {
        _ if network.id == *peer => return vec!["a network cannot peer with itself".to_owned()],
        None => return vec![format!("`{peer}` is not declared")],
        Some(None) => return Vec::new(),
        Some(Some(remote)) => remote,
    };
    let compatible = network
        .provider
        .as_ref()
        .zip(remote.provider.as_ref())
        .is_some_and(|(left, right)| discriminant(left) == discriminant(right) && (!matches!(left, Provider::Digitalocean { .. }) || left.credential_scope() == right.credential_scope()));
    let apart = (!compatible).then(|| format!("the providers of `{}` and `{peer}` do not peer", network.id));
    let overlaps = network.blocks.iter().cartesian_product(&remote.blocks).filter(|(local, other)| local.contains(*other) || other.contains(*local));
    apart.into_iter().chain(overlaps.map(|(local, other)| format!("`{local}` overlaps `{other}` of `{peer}`"))).collect()
}

fn check_subnet(environment: &Environment, network: &Vpc, subnet: &Subnet, root: &Site) -> Vec<Refusal> {
    let Subnet { cidr, machines: members, routes, nat, .. } = subnet;
    let provider = network.provider.as_ref();
    let hosted = matches!(provider, Some(Provider::Digitalocean { .. }));
    let covered = network.blocks.iter().any(|block| block.trunc().contains(&cidr.trunc()));
    let outside = (!covered).then(|| root.key("cidr").refuse(format!("`{cidr}` is outside the blocks of `{}`", network.id)));
    let unknown = root.rows("machines", members).filter_map(|(at, id)| {
        let apart = |machine: &Machine| provider.is_some_and(|provider| !provider.hosts(&machine.capacity)).then(|| format!("`{id}` is at another provider, account or region than `{}`", network.id));
        Some(at.refuse(environment.absent(id).or_else(|| apart(environment.machine(id)?))?))
    });
    let destinations = root.rows("routes", routes);
    let routed = destinations.clone().flat_map(|(at, StaticRoute { to, via })| {
        let holders = || network.subnets.iter().filter(|held| held.machines.contains(via)).map(|held| held.cidr.trunc()).unique();
        let gateway = match provider {
            None | Some(Provider::Digitalocean { .. }) => (!members.contains(via)).then(|| format!("`{via}` must belong to the subnet it routes for")),
            Some(_) => (!holders().exactly_one().is_ok_and(|held| held != cidr.trunc())).then(|| format!("`{via}` must belong to exactly one other subnet of `{}`", network.id)),
        };
        let family = (to.addr().is_ipv4() != cidr.addr().is_ipv4()).then(|| format!("`{to}` has another address family than `{cidr}`"));
        let connected = cidr.contains(to).then(|| format!("`{to}` overrides the connected route of `{cidr}`"));
        let faults = [family.map(|reason| ("to", reason)), connected.map(|reason| ("to", reason)), gateway.map(|reason| ("via", reason))];
        let canonical = canonical(at.key("to"), *to);
        faults.into_iter().flatten().map(move |(field, reason)| at.key(field).refuse(reason)).chain(canonical)
    });
    let translated = nat.iter().flat_map(|nat| {
        let at = root.key("nat");
        let defaulted = routes.iter().any(|route| route.to.addr().is_ipv4() && route.to.prefix_len() == 0);
        let faults = [
            (!hosted).then(|| at.clone().refuse("the engine deploys managed NAT through DigitalOcean")),
            (hosted && nat.origin == Origin::Create && nat.size.is_none()).then(|| at.key("size").refuse("a new DigitalOcean NAT gateway needs a size")),
            cidr.addr().is_ipv6().then(|| at.clone().refuse("a NAT gateway needs an IPv4 subnet")),
            defaulted.then(|| at.refuse("the subnet's own default route conflicts with a NAT gateway")),
        ];
        faults.into_iter().flatten()
    });
    let twice = repeated(destinations.map(|(at, route)| (route.to.trunc(), at)), |to| format!("`{to}` is routed more than once"));
    outside.into_iter().chain(unknown).chain(listed(&root.key("machines"), members)).chain(twice).chain(routed).chain(translated).collect()
}
