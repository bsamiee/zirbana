use core::iter;
use core::mem::discriminant;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::NEVec;

use crate::environment::{Environment, Scope};
use crate::errors::{Refusal, Site, grouped, listed, repeated};
use crate::machine::{Capacity, ProviderLocation, ProviderScope};
use crate::names::{HttpsEndpoint, VariableName};
use crate::project::index;
use crate::provider::ProviderName;
use crate::reference::{Id, Kind, Origin, ResourceOptions};
use crate::route::Ingress;
use crate::schema::{builder, record};

// --- [VALUES] --------------------------------------------------------------------------

pub const INTERNET: [IpNet; 2] = [IpNet::new_assert(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0), IpNet::new_assert(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)];

const DIGITALOCEAN_RESERVED: [IpNet; 3] =
    [IpNet::new_assert(IpAddr::V4(Ipv4Addr::new(10, 229, 0, 0)), 16), IpNet::new_assert(IpAddr::V4(Ipv4Addr::new(10, 244, 0, 0)), 15), IpNet::new_assert(IpAddr::V4(Ipv4Addr::new(10, 246, 0, 0)), 24)];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLOUD_NETWORKS]

#[record]
#[schemars(description = "Private address space with its subnets and routes.", transform = builder(&["id", "blocks"]))]
pub struct Vpc {
    pub id: Id<{ Kind::Network }>,
    #[schemars(with = "Vec<IpNet>", length(min = 1), description = "Nonoverlapping IPv4 or IPv6 CIDR blocks for the network. A new AWS VPC takes IPv4 blocks from `/16` to `/28`.")]
    pub blocks: NEVec<IpNet>,
    #[schemars(description = "Have AWS pick an IPv6 range for the network, beside its `blocks`. Azure takes one you state in `blocks`.")]
    pub ipv6: bool = false,
    pub subnets: Vec<Subnet> = Vec::new(),
    #[schemars(description = "Other networks in this environment to peer with. Declare each peering once.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<Id<{ Kind::Network }>> = Vec::new(),
    #[schemars(description = "Source CIDRs for public SSH on a virtual network this environment creates. Required when a machine in the network exposes SSH.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub operators: Vec<IpNet> = Vec::new(),
    #[schemars(description = "Provider, account and location of the network. Omit it for a private network that already connects the machines.")]
    pub provider: Option<Provider> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl Vpc {
    pub(crate) fn contains(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.subnets.iter().any(|subnet| subnet.machines.contains(machine)) }

    #[must_use]
    pub fn is_peered_with(&self, other: &Self) -> bool { self.peers.contains(&other.id) || other.peers.contains(&self.id) }

    #[must_use]
    pub fn gateway<'subnet>(&self, near: &'subnet Subnet, far: &Subnet, destination: IpNet) -> Option<&'subnet Id<{ Kind::Machine }>> {
        let local = match &self.provider {
            Some(Provider::Google(_)) => None,
            Some(Provider::Digitalocean(_)) => Some(&far.cidr),
            None | Some(Provider::Aws(_) | Provider::Azure(_)) => self.blocks.iter().find(|block| block.contains(&far.cidr)),
        }?;
        let overriding = near.routes.iter().filter(|route| route.to.contains(&destination) && route.to.prefix_len() >= local.prefix_len());
        overriding.max_by_key(|route| route.to.prefix_len()).map(|route| &route.via)
    }
}

#[record]
#[schemars(description = "Address range of a network, with the machines and routes in it.", transform = builder(&["cidr"]))]
pub struct Subnet {
    #[schemars(description = "Range of the subnet inside a block of its network. New subnets take `/16` to `/28` at AWS and DigitalOcean, and up to `/29` at Azure and Google Cloud.")]
    pub cidr: IpNet,
    #[schemars(description = "Machines with an address in the subnet. A provider's machine joins one subnet.")]
    pub machines: Vec<Id<{ Kind::Machine }>> = Vec::new(),
    pub routes: Vec<StaticRoute> = Vec::new(),
    #[schemars(description = "AWS Availability Zone or Google Cloud region of the subnet, required for a new one. Omit it at other providers.")]
    pub location: Option<ProviderName> = None,
    #[schemars(description = "Give the subnet a part of the IPv6 range that AWS picks for the network, beside its `cidr`.")]
    pub ipv6: bool = false,
    #[schemars(description = "NAT gateway for outbound traffic from this IPv4 subnet.")]
    pub nat: Option<Nat> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[record]
#[schemars(description = "Range of addresses that a subnet reaches through a machine of its network.", transform = builder(&["to", "via"]))]
pub struct StaticRoute {
    pub to: IpNet,
    #[schemars(description = "The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet.")]
    pub via: Id<{ Kind::Machine }>,
}

#[record]
#[schemars(description = "Gateway through which machines without a public address reach the internet.", transform = builder(&[]))]
pub struct Nat {
    #[schemars(description = "Range of the subnet that holds an AWS gateway, which has its own way to the internet. Required at AWS alone.")]
    pub uplink: Option<IpNet> = None,
    #[schemars(description = "Size of a DigitalOcean gateway, required for a new one. The other providers sell no sizes.")]
    pub size: Option<NonZero<u64>> = None,
    #[schemars(description = "Allocated, unassigned public IPv4 addresses of the provider account. DigitalOcean takes one, Azure up to 16. Omit to let the provider choose.")]
    pub addresses: Vec<Ipv4Addr> = Vec::new(),
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

// --- [PROVIDERS]

#[record(derive_more::From)]
#[schemars(rename = "NetworkProvider", description = "Cloud provider, account, and location of the private network.")]
pub enum Provider {
    #[serde(rename = "aws.vpc")]
    #[schemars(description = "Amazon VPC in one region.", transform = builder(&["region"]))]
    Aws(Region),
    #[from]
    #[serde(rename = "azure.virtualNetwork")]
    #[schemars(description = "Azure virtual network in one region of a resource group.", transform = builder(&["subscription", "resourceGroup", "region"]))]
    Azure(ResourceGroup),
    #[serde(rename = "digitalocean.vpc")]
    #[schemars(description = "DigitalOcean VPC network in one region.", transform = builder(&["region"]))]
    Digitalocean(Region),
    #[from]
    #[serde(rename = "google.vpc")]
    #[schemars(description = "Google Cloud VPC network of a project. Each of its subnets states a region.", transform = builder(&["project"]))]
    Google(CloudProject),
}

#[record]
#[schemars(inline)]
#[expect(clippy::struct_field_names, reason = "Each field is the option a team writes")]
pub struct Region {
    pub region: ProviderName,
    pub credential: Option<VariableName> = None,
}

#[record]
#[schemars(inline)]
#[expect(clippy::struct_field_names, reason = "Each field is the option a team writes")]
pub struct ResourceGroup {
    pub subscription: ProviderName,
    pub resource_group: ProviderName,
    pub region: ProviderName,
    pub credential: Option<VariableName> = None,
}

#[record]
#[schemars(inline)]
pub struct CloudProject {
    pub project: ProviderName,
    pub credential: Option<VariableName> = None,
}

impl Provider {
    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Aws(Region { credential, .. }) | Self::Digitalocean(Region { credential, .. }) | Self::Azure(ResourceGroup { credential, .. }) | Self::Google(CloudProject { credential, .. }) =>
                credential.as_ref(),
        }
    }

    #[must_use]
    pub fn hosts(&self, capacity: &Capacity) -> bool { capacity.provider_scope().is_some_and(|held| self.scope().shares_region(held)) }

    fn scope(&self) -> ProviderScope<'_> {
        let location = match self {
            Self::Aws(Region { region, .. }) => ProviderLocation::Aws { region, zone: None },
            Self::Azure(ResourceGroup { subscription, region, .. }) => ProviderLocation::Azure { subscription, region, zone: None },
            Self::Digitalocean(Region { region, .. }) => ProviderLocation::Digitalocean { region: Some(region) },
            Self::Google(CloudProject { project, .. }) => ProviderLocation::Google { project, zone: None },
        };
        ProviderScope { credential: self.credential_scope(), location }
    }

    fn unfit(&self, range: &IpNet) -> Option<String> {
        let length = range.prefix_len();
        let (fits, taken) = match (self, range) {
            (Self::Aws(_), IpNet::V4(_)) => ((16..=28).contains(&length), "AWS takes `/16` to `/28`"),
            (Self::Aws(_), IpNet::V6(_)) => ((44..=64).contains(&length) && length.is_multiple_of(4), "AWS takes every fourth IPv6 prefix from `/44` to `/64`"),
            (Self::Azure(_), IpNet::V4(_)) => ((2..=29).contains(&length), "Azure takes `/2` to `/29`"),
            (Self::Azure(_), IpNet::V6(_)) => (length == 64, "Azure takes IPv6 as `/64` alone"),
            (Self::Digitalocean(_), IpNet::V4(range)) => ((16..=28).contains(&length) && range.network().is_private(), "DigitalOcean takes private ranges from `/16` to `/28`"),
            (Self::Google(_), IpNet::V4(_)) => ((4..=29).contains(&length), "Google Cloud takes `/4` to `/29`"),
            (Self::Digitalocean(_), IpNet::V6(_)) => (false, "DigitalOcean takes IPv4 alone"),
            (Self::Google(_), IpNet::V6(_)) => (false, "Google Cloud takes IPv4 alone"),
        };
        let reserved = DIGITALOCEAN_RESERVED.iter().filter(|_| matches!(self, Self::Digitalocean(_))).find(|reserved| overlap(reserved, range));
        let reserved = reserved.map(|reserved| format!("`{range}` overlaps `{reserved}`, which DigitalOcean reserves"));
        (!fits).then(|| format!("`{range}` does not fit. {taken}")).or(reserved)
    }

    fn misplaced(&self, Subnet { location, origin, .. }: &Subnet) -> Option<String> {
        match (self, location) {
            (Self::Aws(Region { region, .. }), None) if *origin == Origin::Create => Some(format!("a new subnet needs its Availability Zone, such as `{region}a`")),
            (Self::Google(_), None) if *origin == Origin::Create => Some("a new subnet needs its region, such as `us-east1`".to_owned()),
            (Self::Aws(Region { region, .. }), Some(zone)) if !zone.starts_with(&**region) && !zone.contains("-az") => Some(format!("`{zone}` is no Availability Zone of `{region}`")),
            (Self::Azure(ResourceGroup { region, .. }) | Self::Digitalocean(Region { region, .. }), Some(place)) if !place.eq_ignore_ascii_case(region) =>
                Some(format!("`{place}` is not `{region}`, the region of the whole network")),
            _ => None,
        }
    }

    fn reaches(&self, location: &str, zone: &str) -> bool {
        match self {
            Self::Aws(Region { region, .. }) => location == zone || location.starts_with(&**region) != zone.starts_with(&**region),
            Self::Google(_) => zone.rsplit_once('-').is_some_and(|(region, _)| region == location),
            Self::Azure(_) | Self::Digitalocean(_) => true,
        }
    }
}

// --- [MESH_NETWORKS]

#[record(derive_more::Display, derive_more::From)]
#[schemars(description = "Private connectivity over an existing overlay network.")]
pub enum Mesh {
    #[serde(rename = "tailscale.tailnet")]
    #[schemars(description = "Tailscale network that already connects the machines.", transform = builder(&["tailnet"]))]
    #[display("Tailscale {}", _0.tailnet)]
    Tailscale(Tailnet),
    #[serde(rename = "netbird.network")]
    #[schemars(description = "NetBird network that already connects the machines.", transform = builder(&["endpoint"]))]
    #[display("NetBird {}", _0.endpoint.as_ref().origin().ascii_serialization())]
    Netbird(Netbird),
}

#[record]
#[schemars(inline)]
#[expect(clippy::struct_field_names, reason = "Each field is the option a team writes")]
pub struct Tailnet {
    pub tailnet: ProviderName,
    pub credential: Option<VariableName> = None,
}

#[record]
#[schemars(inline)]
pub struct Netbird {
    #[schemars(description = "Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract.")]
    pub endpoint: HttpsEndpoint,
    pub credential: Option<VariableName> = None,
}

impl Mesh {
    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Tailscale(Tailnet { credential, .. }) | Self::Netbird(Netbird { credential, .. }) => credential.as_ref(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { environment, site, routes, .. } = scope;
    let networks = site.rows("networks", &environment.networks);
    let declared = networks.clone().flat_map(|(at, network)| {
        let subnets = at.rows("subnets", &network.subnets).flat_map(|(at, subnet)| check_subnet(scope, network, subnet, &at));
        check_network(network, &at).into_iter().chain(subnets).collect_vec()
    });
    let ranges = networks.map(|(at, network)| {
        let subnets = at.rows("subnets", &network.subnets).map(|(at, subnet)| (at.key("cidr"), &subnet.cidr));
        let shared = match &network.provider {
            Some(Provider::Digitalocean(Region { credential, .. })) => (None, credential.as_ref()),
            None | Some(_) => (Some(at), None),
        };
        (shared, subnets)
    });
    let ranges = grouped::<_, _, Vec<_>>(ranges).into_values().flat_map(overlapping);
    let ingress = environment.public_ingress(routes.iter().map(|(_, route)| route));
    check_operators(site, environment, ingress).into_iter().chain(declared).chain(ranges).chain(check_members(scope)).chain(check_peerings(scope)).collect()
}

#[must_use]
pub fn check_operators(root: &Site, environment: &Environment, ingress: Option<&Ingress>) -> Vec<Refusal> {
    let refused = root.rows("networks", &environment.networks).flat_map(|(at, network)| {
        let managed = network.provider.is_some() && network.origin == Origin::Create;
        let exposed = environment.public_ssh(network).collect_vec();
        let refuse = |reason: String| vec![at.key("operators").refuse(reason)];
        match (managed, network.operators.as_slice(), exposed.as_slice()) {
            (false, [_, ..], _) => refuse("the engine opens SSH only on a network it creates at a provider. Omit the ranges, and open SSH where the network is managed".to_owned()),
            (true, [], [(machine, _), ..]) => refuse(format!("`{}` takes SSH at a public address. State the source ranges that reach it, such as `203.0.113.0/24`", machine.id)),
            (true, [_, ..], _) if IpNet::aggregate(&network.operators) != INTERNET => {
                let clashing = exposed.iter().filter(|(_, port)| environment.ingress_ports(network, ingress).contains(&port.get()));
                let refused = clashing.map(|(machine, port)| {
                    let reason = format!("public routes open TCP port {port} on `{}` to every IPv4 and IPv6 address, and its `operators` name fewer. Use another port for SSH", network.id);
                    Site::from(&machine.id).keys(&["connection", "port"]).refuse(reason)
                });
                refused.collect()
            }
            _ => Vec::new(),
        }
    });
    refused.collect()
}

fn check_network(network: &Vpc, root: &Site) -> Vec<Refusal> {
    let blocks = root.rows("blocks", &network.blocks);
    let native = iter::once(&network.origin).chain(network.subnets.iter().map(|subnet| &subnet.origin)).any(|origin| origin.id().is_some());
    let unowned = (network.provider.is_none() && native).then(|| root.key("provider").refuse("a native ID needs the provider that issued it"));
    let unfit = match &network.provider {
        Some(provider @ Provider::Aws(_)) if network.origin == Origin::Create => {
            let assigned = |block: &IpNet| block.addr().is_ipv6().then(|| format!("AWS creates a VPC of IPv4 blocks alone, and `{block}` is IPv6. State `ipv6` for a range that AWS picks"));
            blocks.clone().filter_map(|(at, block)| Some(at.refuse(assigned(block).or_else(|| provider.unfit(block))?))).collect()
        }
        Some(provider @ Provider::Digitalocean(_)) if network.origin == Origin::Create && network.subnets.is_empty() => {
            let unfit = blocks.clone().map(|(at, block)| Some(at.refuse(provider.unfit(block)?)));
            unfit.collect::<Option<Vec<_>>>().unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let unpicked = network.ipv6 && !matches!(network.provider, Some(Provider::Aws(_)));
    let unpicked = unpicked.then(|| root.key("ipv6").refuse("AWS alone picks an IPv6 range for a network. Leave it out"));
    let spelled = root.rows("operators", &network.operators).chain(blocks.clone()).filter_map(canonical);
    spelled.chain(unowned).chain(unpicked).chain(unfit).chain(overlapping(blocks)).collect()
}

fn check_subnet(scope: &Scope<'_>, network: &Vpc, subnet: &Subnet, root: &Site) -> Vec<Refusal> {
    let Subnet { cidr, machines, location, ipv6, origin, .. } = subnet;
    let provider = network.provider.as_ref();
    let outside = network.blocks.iter().all(|block| !block.contains(cidr)).then(|| root.key("cidr").refuse(format!("`{cidr}` is outside the blocks of `{}`", network.id)));
    let unfit = provider.filter(|_| *origin == Origin::Create).and_then(|provider| provider.unfit(cidr)).map(|reason| root.key("cidr").refuse(reason));
    let misplaced = provider.and_then(|provider| provider.misplaced(subnet)).map(|reason| root.key("location").refuse(reason));
    let unnumbered = match (ipv6, cidr) {
        (true, IpNet::V6(_)) => Some(format!("`{cidr}` is an IPv6 range already")),
        (true, IpNet::V4(_)) => (!network.ipv6).then(|| format!("`{}` has no IPv6 range to take a part of. State `ipv6` there too", network.id)),
        (false, _) => None,
    };
    let unnumbered = unnumbered.map(|reason| root.key("ipv6").refuse(reason));
    let apart = |id: &Id<{ Kind::Machine }>| {
        let (provider, capacity) = (provider?, &scope.machine(id)?.capacity);
        let foreign = (!provider.hosts(capacity)).then(|| format!("`{id}` is at another provider, account or region than `{}`", network.id));
        let zoned = || {
            let (location, zone) = (location.as_ref()?, capacity.provider_scope()?.location.zone()?);
            (!provider.reaches(location, zone)).then(|| format!("`{id}` is in `{zone}`, and the subnet in `{location}`"))
        };
        foreign.or_else(zoned)
    };
    let members = root.rows("machines", machines).filter_map(|(at, id)| Some(at.refuse(scope.absent(id).or_else(|| apart(id))?)));
    let settled = root.rows("machines", machines).filter_map(|(at, id)| {
        let capacity = &scope.machine(id)?.capacity;
        let named = capacity.launch_subnet().filter(|_| provider.is_some_and(|provider| provider.hosts(capacity)))?;
        let reason = format!("`{id}` launches in subnet `{named}`, and `{}` lists it in `{cidr}`. State one of the two", network.id);
        Some(Refusal { related: Box::new([Site::from(id).key("capacity")]), ..at.refuse(reason) })
    });
    let single = [canonical((root.key("cidr"), cidr)), outside, unfit, misplaced, unnumbered];
    let routes = check_routes(scope.environment, network, subnet, root);
    single.into_iter().flatten().chain(members).chain(settled).chain(listed(&root.key("machines"), machines)).chain(routes).chain(check_nat(network, subnet, root)).collect()
}

fn check_routes(environment: &Environment, network: &Vpc, Subnet { cidr, machines, routes, ipv6, .. }: &Subnet, root: &Site) -> Vec<Refusal> {
    let rows = root.rows("routes", routes);
    let twice = repeated(rows.clone().map(|(at, route)| (route.to.trunc(), at)), |to| format!("`{to}` is routed already"));
    let taken = |to: IpNet| match &network.provider {
        _ if to.addr().is_ipv4() != cidr.addr().is_ipv4() && !(*ipv6 && to.addr().is_ipv6()) => Some(format!("`{to}` has another address family than `{cidr}`")),
        _ if cidr.contains(&to) => Some(format!("`{to}` is inside `{cidr}`, whose machines reach each other directly")),
        Some(Provider::Google(_)) => {
            let connected = environment.networks.iter().filter(|other| other.id == network.id || network.is_peered_with(other)).flat_map(|other| &other.subnets);
            let holder = connected.map(|held| held.cidr).find(|held| held.contains(&to))?;
            Some(format!("`{to}` is inside subnet `{holder}`, where Google Cloud takes no static route"))
        }
        Some(Provider::Aws(_)) if network.origin == Origin::Create => {
            let within = network.blocks.iter().any(|block| block.contains(&to) && block.trunc() != to);
            let is_partial = within && network.subnets.iter().all(|held| held.cidr.trunc() != to);
            is_partial.then(|| format!("inside its network AWS routes a whole subnet alone, and `{to}` is none of `{}`", network.id))
        }
        _ => None,
    };
    let unreached = |via: &Id<{ Kind::Machine }>| match &network.provider {
        None | Some(Provider::Digitalocean(_)) => (!machines.contains(via)).then(|| format!("`{via}` is not in `{cidr}`, the subnet it routes for")),
        Some(Provider::Aws(_) | Provider::Azure(_) | Provider::Google(_)) => {
            let is_beside = network.subnets.iter().any(|held| held.cidr != *cidr && held.machines.contains(via));
            (!is_beside).then(|| format!("`{via}` is in no other subnet of `{}`. A next hop stands outside the subnet it routes for", network.id))
        }
    };
    let refused = rows.flat_map(|(at, StaticRoute { to, via })| {
        let (to_at, via_at) = (at.key("to"), at.key("via"));
        [taken(to.trunc()).map(|reason| to_at.clone().refuse(reason)), canonical((to_at, to)), unreached(via).map(|reason| via_at.refuse(reason))].into_iter().flatten()
    });
    refused.chain(twice).collect()
}

fn check_nat(network: &Vpc, Subnet { cidr, routes, nat, .. }: &Subnet, root: &Site) -> Vec<Refusal> {
    let Some(Nat { uplink, size, addresses, origin, .. }) = nat else { return Vec::new() };
    let (at, provider, is_new, [everywhere, _]) = (root.key("nat"), network.provider.as_ref(), *origin == Origin::Create, INTERNET);
    let unprovided = provider.is_none().then(|| format!("a NAT gateway needs a `provider` in `{}`", network.id));
    let untranslated = cidr.addr().is_ipv6().then(|| format!("a NAT gateway translates IPv4, and `{cidr}` is IPv6"));
    let replaced = routes.iter().find(|route| route.to == everywhere);
    let replaced = replaced.map(|route| format!("the subnet routes `{everywhere}` through `{}` already. State that route or the gateway", route.via));
    let unplaced = match (provider, uplink) {
        (Some(Provider::Aws(_)), None) => Some("an AWS NAT gateway stands in another subnet. State the range of one with its own way to the internet".to_owned()),
        (Some(Provider::Aws(_)), Some(range)) => {
            let is_open = |held: &Subnet| held.cidr == *range && range.addr().is_ipv4() && held.nat.is_none() && held.routes.iter().all(|route| route.to != everywhere);
            (!network.subnets.iter().any(is_open)).then(|| format!("`{range}` is no IPv4 subnet of `{}` with its own way to the internet", network.id))
        }
        (Some(Provider::Azure(_) | Provider::Digitalocean(_) | Provider::Google(_)), Some(_)) => Some("a NAT gateway stands in another subnet at AWS alone. Leave it out".to_owned()),
        (None, _) | (_, None) => None,
    };
    let missized = match (provider, size) {
        (Some(Provider::Digitalocean(_)), None) if is_new => Some("a new NAT gateway needs a size at DigitalOcean".to_owned()),
        (Some(Provider::Aws(_) | Provider::Azure(_) | Provider::Google(_)), Some(_)) => Some("NAT gateways have a size at DigitalOcean alone. Leave it out".to_owned()),
        _ => None,
    };
    let most = match provider {
        Some(Provider::Digitalocean(_)) if is_new => Some(1),
        Some(Provider::Azure(_)) => Some(16),
        _ => None,
    };
    let crowded = most.filter(|most| addresses.len() > *most).map(|most| format!("a NAT gateway of this provider takes at most {most} of these {} addresses", addresses.len()));
    let whole = [unprovided, untranslated, replaced].into_iter().flatten().map(|reason| at.clone().refuse(reason));
    let fields = [("uplink", unplaced), ("size", missized), ("addresses", crowded)];
    whole.chain(fields.into_iter().filter_map(|(field, reason)| Some(at.key(field).refuse(reason?)))).chain(listed(&at.key("addresses"), addresses)).collect()
}

fn check_members(scope: &Scope<'_>) -> Vec<Refusal> {
    let members = scope.site.rows("networks", &scope.environment.networks).flat_map(|(within, network)| {
        let machines = within.rows("subnets", &network.subnets).flat_map(|(within, subnet)| within.rows("machines", &subnet.machines).unique_by(|&(_, id)| id));
        let is_hosted = |id: &Id<{ Kind::Machine }>| network.provider.as_ref().zip(scope.machine(id)).is_some_and(|(provider, machine)| provider.hosts(&machine.capacity));
        machines.filter(|&(_, id)| is_hosted(id)).map(|(at, id)| (id, at)).collect_vec()
    });
    repeated(members, |id| format!("`{id}` is in another subnet already, and a provider's machine joins one"))
}

fn check_peerings(scope: &Scope<'_>) -> Vec<Refusal> {
    let topology = index(scope.environment.networks.iter().map(|network| (&network.id, network)));
    let peerings = scope.site.rows("networks", &scope.environment.networks).flat_map(|(at, network)| at.rows("peers", &network.peers).map(move |(at, peer)| (at, network, peer)));
    let ends = peerings.clone().map(|(at, network, peer)| (((&network.id).min(peer), (&network.id).max(peer)), at));
    let twice = repeated(ends, |(network, peer)| format!("`{network}` and `{peer}` peer already. Declare a peering at one of them"));
    let refused = peerings.unique_by(|&(_, network, peer)| (&network.id, peer)).flat_map(|(at, network, peer)| {
        let reasons = match topology.get(peer) {
            _ if network.id == *peer => vec!["a network cannot peer with itself".to_owned()],
            Some(Some(remote)) => unpeered(network, remote),
            Some(None) | None => scope.absent(peer).into_iter().collect(),
        };
        reasons.into_iter().map(move |reason| at.clone().refuse(reason))
    });
    refused.chain(twice).collect()
}

fn unpeered(network: &Vpc, remote: &Vpc) -> Vec<String> {
    let (near, far) = (&network.id, &remote.id);
    let apart = match (&network.provider, &remote.provider) {
        (Some(Provider::Digitalocean(own)), Some(Provider::Digitalocean(other))) =>
            (own.credential != other.credential).then(|| format!("DigitalOcean peers networks of one account, and `{near}` and `{far}` state different credentials")),
        (Some(own), Some(other)) => (discriminant(own) != discriminant(other)).then(|| format!("`{near}` and `{far}` are at different providers")),
        (None, _) | (_, None) => Some(format!("a peering needs a `provider` in `{near}` and in `{far}`")),
    };
    let shared = network.blocks.iter().cartesian_product(&remote.blocks).filter(|(own, other)| overlap(own, other));
    apart.into_iter().chain(shared.map(|(own, other)| format!("`{own}` overlaps `{other}` of `{far}`"))).collect()
}

pub(crate) fn canonical((at, range): (Site, &IpNet)) -> Option<Refusal> { (*range != range.trunc()).then(|| at.refuse(format!("`{range}` has host bits set. Use `{}`", range.trunc()))) }

#[must_use]
pub fn overlap(left: &IpNet, right: &IpNet) -> bool { left.contains(right) || right.contains(left) }

fn overlapping<'range>(ranges: impl IntoIterator<Item = (Site, &'range IpNet)>) -> Vec<Refusal> {
    let widest_first = ranges.into_iter().sorted_by_key(|(_, range)| range.trunc());
    let nested = widest_first.scan(None::<(Site, &IpNet)>, |held, (at, inner)| match held {
        Some((related, outer)) if outer.contains(inner) => Some(Some(Refusal { related: Box::new([related.clone()]), ..at.refuse(format!("`{inner}` overlaps `{outer}`")) })),
        _ => {
            *held = Some((at, inner));
            Some(None)
        }
    });
    nested.flatten().collect()
}
