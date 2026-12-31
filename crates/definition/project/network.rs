use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::{num::NonZero, ops::RangeInclusive};
use std::collections::BTreeSet;

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use nonempty_collections::NEVec;

use crate::errors::{Refusal, Site, prefixed};
use crate::machine::{Capacity, MachineReference};
use crate::names::{HttpsEndpoint, TailscaleTag, VariableName};
use crate::provider::{ProviderLocation, ProviderName, ProviderScope};
use crate::reference::{EnvironmentAddress, Id, Kind, Origin, ResourceOptions};
use crate::schema::{builder, record, words};

// --- [VALUES] --------------------------------------------------------------------------

pub const INTERNET: [IpNet; 2] = [IpNet::new_assert(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0), IpNet::new_assert(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)];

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
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub peers: BTreeSet<Id<{ Kind::Network }>> = BTreeSet::new(),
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

    pub fn is_peered_with(&self, other: &Self) -> bool { self.peers.contains(&other.id) || other.peers.contains(&self.id) }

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
    pub machines: BTreeSet<MachineReference> = BTreeSet::new(),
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
    pub addresses: BTreeSet<Ipv4Addr> = BTreeSet::new(),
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

pub(crate) struct Limits {
    pub(crate) name: &'static str,
    pub(crate) ipv4: RangeInclusive<u8>,
    pub(crate) ipv6: &'static [u8] = &[],
    pub(crate) ranges: RangeLimits = RangeLimits { .. },
    pub(crate) picks_ipv6: bool = false,
    pub(crate) spans_account: bool = false,
    pub(crate) routes_within_subnet: bool = false,
    pub(crate) gateways: GatewayLimits = GatewayLimits { .. },
}

pub(crate) struct RangeLimits {
    pub(crate) needs_ipv4: bool = false,
    pub(crate) is_private: bool = false,
    pub(crate) reserved: &'static [IpNet] = &[],
    pub(crate) alternatives: &'static [IpNet] = &[],
    pub(crate) solitary: &'static [(IpNet, IpNet)] = &[],
}

pub(crate) struct GatewayLimits {
    pub(crate) has_sizes: bool = false,
    pub(crate) has_uplinks: bool = false,
    pub(crate) addresses: usize = usize::MAX,
    pub(crate) new_addresses: usize = usize::MAX,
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
    pub fn credential_scope(&self) -> Option<&VariableName> { self.provider_scope().credential }

    pub fn hosts(&self, capacity: &Capacity) -> bool { capacity.provider_scope().is_some_and(|held| self.provider_scope().shares_region(held)) }

    pub fn provider_scope(&self) -> ProviderScope<'_> {
        let (credential, location, placement) = match self {
            Self::Aws(Region { region, credential }) => (credential, ProviderLocation::Aws { region, zone: None }, None),
            Self::Azure(ResourceGroup { subscription, resource_group, region, credential }) =>
                (credential, ProviderLocation::Azure { subscription, region: Some(region), zone: None }, Some(&**resource_group)),
            Self::Digitalocean(Region { region, credential }) => (credential, ProviderLocation::Digitalocean { region: Some(region) }, None),
            Self::Google(CloudProject { project, credential }) => (credential, ProviderLocation::Google { project, region: None, zone: None }, None),
        };
        ProviderScope { credential: credential.as_ref(), location, placement }
    }

    pub(crate) const fn limits(&self) -> Limits {
        const AWS: RangeLimits = RangeLimits {
            reserved: &[range([0, 0, 0, 0], 8), range([127, 0, 0, 0], 8), range([169, 254, 0, 0], 16), range([224, 0, 0, 0], 4)],
            alternatives: &[range([10, 0, 0, 0], 8), range([172, 16, 0, 0], 12), range([192, 168, 0, 0], 16), range([198, 19, 0, 0], 16)],
            solitary: &[(range([10, 0, 0, 0], 16), range([10, 0, 0, 0], 16)), (range([172, 31, 0, 0], 16), range([172, 16, 0, 0], 12))],
            ..
        };
        const DIGITALOCEAN: RangeLimits = RangeLimits { is_private: true, reserved: &[range([10, 229, 0, 0], 16), range([10, 244, 0, 0], 15), range([10, 246, 0, 0], 24)], .. };
        match self {
            Self::Aws(_) => Limits { name: "AWS", ipv4: 16..=28, ipv6: &[44, 48, 52, 56, 60, 64], ranges: AWS, picks_ipv6: true, gateways: GatewayLimits { has_uplinks: true, .. }, .. },
            Self::Azure(_) => Limits { name: "Azure", ipv4: 2..=29, ranges: RangeLimits { needs_ipv4: true, .. }, gateways: GatewayLimits { addresses: 16, .. }, .. },
            Self::Digitalocean(_) => Limits {
                name: "DigitalOcean",
                ipv4: 16..=28,
                ranges: DIGITALOCEAN,
                spans_account: true,
                routes_within_subnet: true,
                gateways: GatewayLimits { has_sizes: true, new_addresses: 1, .. },
                ..
            },
            Self::Google(_) => Limits { name: "Google Cloud", ipv4: 4..=29, picks_ipv6: true, .. },
        }
    }

    pub(crate) fn unfit(&self, range: &IpNet) -> Option<String> {
        let (length, Limits { name, ipv4, ipv6, ranges: RangeLimits { is_private, reserved, .. }, picks_ipv6, .. }) = (range.prefix_len(), self.limits());
        let fits = match range {
            IpNet::V4(range) => ipv4.contains(&length) && (!is_private || range.network().is_private()),
            IpNet::V6(_) => ipv6.contains(&length),
        };
        let accepted = || {
            let private = if is_private { "private " } else { "" };
            let ipv6 = prefixed(", and IPv6 as ", (!ipv6.is_empty()).then(|| ipv6.iter().map(|length| format!("`/{length}`")).join(", ")));
            let picked = if picks_ipv6 && range.addr().is_ipv6() { ". It picks a range by itself with `ipv6`" } else { "" };
            format!("`{range}` does not fit. {name} takes {private}IPv4 ranges from `/{}` to `/{}`{ipv6}{picked}", ipv4.start(), ipv4.end())
        };
        let reserved = reserved.iter().find(|reserved| overlap(reserved, range)).map(|reserved| format!("`{range}` overlaps `{reserved}`, which {name} reserves"));
        (!fits).then(accepted).or(reserved)
    }

    pub(crate) fn incompatible(&self, held: &IpNet, added: &IpNet) -> Option<String> {
        let Limits { name, ranges: RangeLimits { alternatives, solitary, .. }, .. } = self.limits();
        let whole = |block: &IpNet| alternatives.iter().find(|range| range.contains(block));
        let mixed = whole(held).zip(whole(added)).filter(|(one, other)| one != other);
        let mixed = mixed.map(|(one, other)| format!("`{added}` is of `{other}` and `{held}` of `{one}`. {name} takes one of the two for a network"));
        let is_pair = |one: &IpNet, other: &IpNet| one.contains(held) && other.contains(added) || one.contains(added) && other.contains(held);
        let crowded = solitary.iter().find(|(alone, around)| is_pair(alone, around));
        mixed.or_else(|| crowded.map(|(alone, around)| format!("`{added}` cannot stand beside `{held}`. {name} takes a block of `{alone}` with no other one of `{around}`")))
    }

    pub(crate) fn misplaced(&self, Subnet { location, origin, .. }: &Subnet) -> Option<String> {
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
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub tags: BTreeSet<TailscaleTag> = BTreeSet::new(),
    pub credential: Option<VariableName> = None,
}

#[record]
#[schemars(inline)]
pub struct Netbird {
    #[schemars(description = "Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract.")]
    pub endpoint: HttpsEndpoint,
    #[schemars(description = "Names of the groups that machines join. Policies of the network admit these groups.")]
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub groups: BTreeSet<ProviderName> = BTreeSet::new(),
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
    pub fn provider_scope(&self) -> Option<ProviderScope<'_>> {
        let (credential, location) = match self {
            Self::Tailscale(Tailnet { tailnet, credential, .. }) => (credential, ProviderLocation::Tailscale { tailnet }),
            Self::Netbird(Netbird { endpoint, credential, .. }) => (credential, ProviderLocation::Netbird { endpoint }),
            Self::Wireguard(_) => return None,
        };
        Some(ProviderScope { credential: credential.as_ref(), location, .. })
    }

    pub fn identity(&self, within: &EnvironmentAddress) -> String {
        match self {
            Self::Tailscale(_) | Self::Netbird(_) => self.to_string(),
            Self::Wireguard(_) => format!("{self} of {within}"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn range(address: [u8; 4], length: u8) -> IpNet { IpNet::new_assert(IpAddr::V4(Ipv4Addr::from_octets(address)), length) }

pub(crate) fn host_bits(range: &IpNet) -> Option<String> { (*range != range.trunc()).then(|| format!("`{range}` has host bits set. Use `{}`", range.trunc())) }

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
