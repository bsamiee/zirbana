use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::{iter, num::NonZero};

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use nonempty_collections::NEVec;

use crate::errors::{Refusal, Site, listed};
use crate::machine::{Capacity, MachineReference};
use crate::names::{HttpsEndpoint, TailscaleTag, VariableName};
use crate::provider::{ProviderLocation, ProviderName, ProviderScope};
use crate::reference::{EnvironmentAddress, Id, Kind, Origin, ResourceOptions};
use crate::schema::{builder, record, words};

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
    #[schemars(description = "Have AWS or Google Cloud pick an IPv6 range for the network, beside its `blocks`. Azure takes one you state in `blocks`.")]
    pub ipv6: bool = false,
    pub subnets: Vec<Subnet> = Vec::new(),
    #[schemars(description = "Other networks in this environment to peer with. Declare each peering once.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<Id<{ Kind::Network }>> = Vec::new(),
    #[schemars(description = "SSH source CIDRs for this network, in place of the environment's operators. Required for public SSH on a new provider network when the environment has none.")]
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
    pub(crate) fn contains(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.subnets.iter().any(|subnet| subnet.contains(machine)) }

    #[must_use]
    pub fn is_peered_with(&self, other: &Self) -> bool { self.peers.contains(&other.id) || other.peers.contains(&self.id) }

    pub(crate) fn check(&self, at: &Site) -> Vec<Refusal> {
        let Self { blocks, ipv6, subnets, operators, provider, origin, .. } = self;
        let is_new = *origin == Origin::Create;
        let is_native = iter::once(origin).chain(subnets.iter().map(|subnet| &subnet.origin)).any(|held| held.id().is_some());
        let unowned = (provider.is_none() && is_native).then(|| "a native ID needs the provider that issued it".to_owned());
        let unpicked = (*ipv6 && !matches!(provider, Some(Provider::Aws(_) | Provider::Google(_)))).then(|| "AWS and Google Cloud alone pick an IPv6 range for a network. Leave it out".to_owned());
        let ranges = at.rows("blocks", blocks);
        let unfit = |(at, block): (Site, &IpNet)| {
            let reason = match provider.as_ref()? {
                Provider::Aws(_) if block.addr().is_ipv6() => format!("AWS creates a VPC of IPv4 blocks alone, and `{block}` is IPv6. State `ipv6` for a range that AWS picks"),
                supplier => supplier.unfit(block)?,
            };
            Some(at.refuse(reason))
        };
        let unfit = match provider {
            Some(Provider::Aws(_)) if is_new => ranges.clone().filter_map(unfit).collect(),
            Some(Provider::Digitalocean(_)) if is_new && subnets.is_empty() => ranges.clone().map(unfit).collect::<Option<Vec<_>>>().unwrap_or_default(),
            _ => Vec::new(),
        };
        let spelled = at.rows("operators", operators).chain(ranges.clone()).filter_map(|(at, range)| Some(at.refuse(host_bits(range)?)));
        let within = at.rows("subnets", subnets).flat_map(|(at, subnet)| subnet.check(self, &at));
        at.faults([(&["provider"], unowned), (&["ipv6"], unpicked)]).chain(spelled).chain(unfit).chain(overlapping(ranges)).chain(within).collect()
    }

    pub fn prefixes(&self) -> impl Iterator<Item = IpNet> {
        let routed = self.subnets.iter().filter(|_| matches!(self.provider, Some(Provider::Digitalocean(_)))).map(|subnet| subnet.cidr);
        self.blocks.iter().copied().chain(routed)
    }
}

#[record]
#[schemars(description = "Address range of a network, with the machines and routes in it.", transform = builder(&["cidr"]))]
pub struct Subnet {
    #[schemars(description = "Range of the subnet inside a block of its network. New subnets take `/16` to `/28` at AWS and DigitalOcean, and up to `/29` at Azure and Google Cloud.")]
    pub cidr: IpNet,
    #[schemars(description = "Machines with an address in the subnet, and pools whose members get one. A provider's machine joins one subnet.")]
    pub machines: Vec<MachineReference> = Vec::new(),
    pub routes: Vec<StaticRoute> = Vec::new(),
    #[schemars(description = "AWS Availability Zone or Google Cloud region of the subnet, required for a new one. Omit it at other providers.")]
    pub location: Option<ProviderName> = None,
    #[schemars(description = "Give the subnet an IPv6 range beside its `cidr`, at AWS or Google Cloud. Google Cloud never takes it back.")]
    pub ipv6: Option<Ipv6Access> = None,
    #[schemars(description = "NAT gateway for outbound traffic from this IPv4 subnet.")]
    pub nat: Option<Nat> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl Subnet {
    pub fn members(&self) -> impl Iterator<Item = &Id<{ Kind::Machine }>> + Clone {
        self.machines.iter().filter_map(|reference| if let MachineReference::Machine(machine) = reference { Some(machine) } else { None })
    }

    pub(crate) fn contains(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.members().any(|member| member == machine) }

    fn check(&self, network: &Vpc, at: &Site) -> Vec<Refusal> {
        let (Self { cidr, machines, ipv6, origin, .. }, provider) = (self, network.provider.as_ref());
        let outside = network.blocks.iter().all(|block| !block.contains(cidr)).then(|| format!("`{cidr}` is outside the blocks of `{}`", network.id));
        let unfit = provider.filter(|_| *origin == Origin::Create).and_then(|supplier| supplier.unfit(cidr));
        let misplaced = provider.and_then(|supplier| supplier.misplaced(self));
        let unshared = (!network.ipv6).then(|| format!("`{}` has no IPv6 range to take a part of. State `ipv6` there too", network.id));
        let unnumbered = ipv6.and_then(|access| match (provider, access) {
            _ if cidr.addr().is_ipv6() => Some(format!("`{cidr}` is an IPv6 range already")),
            (Some(Provider::Aws(_)), Ipv6Access::Internal) => Some("the IPv6 addresses of AWS are public. State `external`".to_owned()),
            (Some(Provider::Aws(_)), Ipv6Access::External) | (Some(Provider::Google(_)), Ipv6Access::Internal) => unshared,
            (Some(Provider::Google(_)), Ipv6Access::External) => None,
            (None | Some(Provider::Azure(_) | Provider::Digitalocean(_)), _) => Some("AWS and Google Cloud alone give a subnet an IPv6 range. Leave it out".to_owned()),
        });
        let refused = at.faults([(&["cidr"], host_bits(cidr)), (&["cidr"], outside), (&["cidr"], unfit), (&["location"], misplaced), (&["ipv6"], unnumbered)]);
        refused.chain(listed(&at.key("machines"), machines)).chain(self.check_nat(network, at)).collect()
    }

    fn check_nat(&self, network: &Vpc, at: &Site) -> Vec<Refusal> {
        let Self { cidr, routes, nat, .. } = self;
        let Some(Nat { uplink, size, addresses, origin, .. }) = nat else { return Vec::new() };
        let (is_new, [everywhere, _]) = (*origin == Origin::Create, INTERNET);
        let untranslated = cidr.addr().is_ipv6().then(|| format!("a NAT gateway translates IPv4, and `{cidr}` is IPv6"));
        let routed = routes.iter().find(|route| route.to == everywhere);
        let routed = routed.map(|route| format!("the subnet routes `{everywhere}` through `{}` already. State that route or the gateway", route.via));
        let is_open = |range: &IpNet| {
            let mut open = network.subnets.iter().filter(|held| held.nat.is_none() && held.routes.iter().all(|route| route.to != everywhere));
            range.addr().is_ipv4() && open.any(|held| held.cidr == *range)
        };
        let unplaced = uplink.as_ref().and_then(|range| match &network.provider {
            Some(Provider::Aws(_)) => (!is_open(range)).then(|| format!("`{range}` is no IPv4 subnet of `{}` with its own way to the internet", network.id)),
            Some(Provider::Azure(_) | Provider::Digitalocean(_) | Provider::Google(_)) => Some("a NAT gateway stands in another subnet at AWS alone. Leave it out".to_owned()),
            None => None,
        });
        let unprovided = network.provider.is_none().then(|| format!("a NAT gateway needs a `provider` in `{}`", network.id));
        let sized = size.map(|_| "NAT gateways have a size at DigitalOcean alone. Leave it out".to_owned());
        let (missized, most) = match &network.provider {
            Some(Provider::Digitalocean(_)) if is_new => (size.is_none().then(|| "a new NAT gateway needs a size at DigitalOcean".to_owned()), 1),
            None | Some(Provider::Digitalocean(_)) => (None, usize::MAX),
            Some(Provider::Azure(_)) => (sized, 16),
            Some(Provider::Aws(_) | Provider::Google(_)) => (sized, usize::MAX),
        };
        let crowded = (addresses.len() > most).then(|| format!("a NAT gateway of this provider takes at most {most} of these {} addresses", addresses.len()));
        let refused = at.faults([(&["nat"], unprovided), (&["nat"], untranslated), (&["nat"], routed), (&["nat", "uplink"], unplaced), (&["nat", "size"], missized), (&["nat", "addresses"], crowded)]);
        refused.chain(listed(&at.keys(&["nat", "addresses"]), addresses)).collect()
    }
}

#[words]
#[schemars(description = "Who can reach the IPv6 addresses of a subnet, where the firewall admits them.")]
pub enum Ipv6Access {
    #[schemars(description = "The network and its peers. Google Cloud takes the range from the one of the network, which needs `ipv6` too.")]
    Internal,
    #[schemars(description = "Everybody on the internet. AWS takes the range from the one of the network, which needs `ipv6` too.")]
    External,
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
    #[schemars(description = "Range of another subnet that holds the AWS gateway and has its own way to the internet. State it for a subnet in a constrained Availability Zone, where AWS supports \
        no gateway.")]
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
            (Self::Google(_), IpNet::V6(_)) => (false, "Google Cloud takes IPv4 and picks IPv6 ranges itself, with `ipv6`"),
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

    pub(crate) fn reaches(&self, location: &str, zone: &str) -> bool {
        match self {
            Self::Aws(Region { region, .. }) => location == zone || location.starts_with(&**region) != zone.starts_with(&**region),
            Self::Google(_) => zone.rsplit_once('-').is_some_and(|(region, _)| region == location),
            Self::Azure(_) | Self::Digitalocean(_) => true,
        }
    }
}

// --- [MESH_NETWORKS]

#[record(derive_more::Display, derive_more::From)]
#[schemars(description = "Encrypted network that connects the machines of an environment across suppliers.")]
pub enum Mesh {
    #[serde(rename = "tailscale.tailnet")]
    #[schemars(description = "Tailscale network, reached with the account that owns it.", transform = builder(&["tailnet"]))]
    #[display("Tailscale {}", _0.tailnet)]
    Tailscale(Tailnet),
    #[serde(rename = "netbird.network")]
    #[schemars(description = "NetBird network, hosted or on your own server.", transform = builder(&["endpoint"]))]
    #[display("NetBird {}", _0.endpoint.as_ref().origin().ascii_serialization())]
    Netbird(Netbird),
    #[serde(rename = "wireguard.network")]
    #[schemars(description = "WireGuard network between the machines themselves, without an account. Each machine makes its private key and keeps it.", transform = builder(&[]))]
    #[display("WireGuard")]
    Wireguard(Wireguard),
}

#[record]
#[schemars(inline)]
#[expect(clippy::struct_field_names, reason = "Each field is the option a team writes")]
pub struct Tailnet {
    pub tailnet: ProviderName,
    #[schemars(description = "Tags with which machines join. The policy file of the tailnet has to name an owner for each. Without a tag, a machine belongs to the user of the credential, and its \
        login expires.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<TailscaleTag> = Vec::new(),
    pub credential: Option<VariableName> = None,
}

#[record]
#[schemars(inline)]
pub struct Netbird {
    #[schemars(description = "Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract.")]
    pub endpoint: HttpsEndpoint,
    #[schemars(description = "Names of the groups that machines join. Policies of the network admit these groups.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<ProviderName> = Vec::new(),
    pub credential: Option<VariableName> = None,
}

#[record]
#[schemars(inline)]
pub struct Wireguard {
    #[schemars(description = "Private IPv4 range that numbers the machines, such as `10.77.0.0/24`. By default, the engine picks one that no machine and no declared network uses, and keeps it.")]
    pub range: Option<Ipv4Net> = None,
    #[schemars(description = "UDP port at which machines reach each other. `apply` opens it in the networks it creates, and on machines with `upkeep.firewall` for the others alone.")]
    pub port: NonZero<u16> = const { NonZero::new(51820).unwrap() },
    #[schemars(description = "Largest packet inside the network in bytes. The default passes every usual path. State `1420` where all machines reach each other with packets of 1500 bytes, and up \
        to `8921` in a network with jumbo frames.")]
    pub mtu: NonZero<u16> = const { NonZero::new(1280).unwrap() },
    #[schemars(description = "Machine that forwards between two others when neither has an address that the other reaches. It can read what it forwards.")]
    pub relay: Option<Id<{ Kind::Machine }>> = None,
}

impl Mesh {
    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Tailscale(Tailnet { credential, .. }) | Self::Netbird(Netbird { credential, .. }) => credential.as_ref(),
            Self::Wireguard(_) => None,
        }
    }

    #[must_use]
    pub fn identity(&self, within: &EnvironmentAddress) -> String {
        match self {
            Self::Tailscale(_) | Self::Netbird(_) => self.to_string(),
            Self::Wireguard(_) => format!("{self} of {within}"),
        }
    }

    pub(crate) fn check(&self, at: &Site) -> Vec<Refusal> {
        match self {
            Self::Tailscale(Tailnet { tags, .. }) => listed(&at.keys(&["tailscale.tailnet", "tags"]), tags),
            Self::Netbird(Netbird { groups, .. }) => listed(&at.keys(&["netbird.network", "groups"]), groups),
            Self::Wireguard(_) => Vec::new(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn host_bits(range: &IpNet) -> Option<String> { (*range != range.trunc()).then(|| format!("`{range}` has host bits set. Use `{}`", range.trunc())) }

#[must_use]
pub fn overlap(left: &IpNet, right: &IpNet) -> bool { left.contains(right) || right.contains(left) }

pub(crate) fn overlapping<'range>(ranges: impl IntoIterator<Item = (Site, &'range IpNet)>) -> Vec<Refusal> {
    let widest_first = ranges.into_iter().sorted_by_key(|(_, range)| range.trunc());
    let nested = widest_first.scan(None::<(Site, &IpNet)>, |held, (at, inner)| match held {
        Some((related, outer)) if outer.contains(inner) => Some(Some(at.refuse(format!("`{inner}` overlaps `{outer}`")).beside(related.clone()))),
        _ => {
            *held = Some((at, inner));
            Some(None)
        }
    });
    nested.flatten().collect()
}
