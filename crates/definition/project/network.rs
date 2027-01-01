use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeSet;

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use nonempty_collections::NEVec;

use crate::errors::{Refusal, Site};
use crate::machine::{Capacity, MachineReference};
use crate::names::{HttpsEndpoint, TailscaleTag, VariableName};
use crate::provider::{ProviderAccount, ProviderName, ProviderScope, azure};
use crate::reference::{EnvironmentAddress, Id, Kind, Origin};
use crate::schema::{builder, record, words};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLOUD_NETWORKS]

#[record(managed)]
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
}

impl Vpc {
    pub fn is_peered_with(&self, other: &Self) -> bool { self.peers.contains(&other.id) || other.peers.contains(&self.id) }

    pub fn prefixes(&self) -> impl Iterator<Item = IpNet> {
        let routed = self.subnets.iter().filter(|_| matches!(self.provider, Some(Provider::Digitalocean(_)))).map(|subnet| subnet.cidr);
        self.blocks.iter().copied().chain(routed)
    }
}

#[record(managed)]
#[schemars(description = "Address range of a network, with the machines and routes in it.", transform = builder(&["cidr"]))]
pub struct Subnet {
    #[schemars(description = "Range of the subnet in a block of its network. New ones take `/16` to `/28` at AWS, to `/24` beside the first at DigitalOcean, and to `/29` at Azure and Google Cloud.")]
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

#[record(managed)]
#[schemars(description = "Gateway through which machines without a public address reach the internet.", transform = builder(&[]))]
pub struct Nat {
    #[schemars(description = "Range of another subnet that holds the AWS gateway and has its own way to the internet. State it for a subnet in a constrained Availability Zone, where AWS supports \
        no gateway.")]
    pub uplink: Option<IpNet> = None,
    #[schemars(description = "Size of a DigitalOcean gateway, required for a new one. The other providers sell no sizes.")]
    pub size: Option<NonZero<u64>> = None,
    #[schemars(description = "Allocated, unassigned public IPv4 addresses of the provider account. DigitalOcean takes one, Azure up to 16. Omit to let the provider choose.")]
    pub addresses: BTreeSet<Ipv4Addr> = BTreeSet::new(),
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

impl Provider {
    pub fn hosts(&self, capacity: &Capacity) -> bool { capacity.provider_scope().is_some_and(|held| self.provider_scope().shares_region(held)) }

    pub fn provider_scope(&self) -> ProviderScope<'_> {
        match self {
            Self::Aws(Region { region, credential }) => ProviderAccount::Aws.scope(credential.as_ref(), Some(region)),
            Self::Azure(ResourceGroup { subscription, resource_group, region, credential }) =>
                ProviderScope { placement: Some(resource_group), ..ProviderAccount::Azure { subscription }.scope(credential.as_ref(), Some(region)) },
            Self::Digitalocean(Region { region, credential }) => ProviderAccount::Digitalocean.scope(credential.as_ref(), Some(region)),
            Self::Google(CloudProject { project, credential }) => ProviderAccount::Google { project }.scope(credential.as_ref(), None),
        }
    }

    pub(crate) fn misplaced(&self, Subnet { location, origin, .. }: &Subnet) -> Option<String> {
        match (self, location) {
            (Self::Aws(Region { region, .. }), None) if *origin == Origin::Create => Some(format!("a new subnet needs its Availability Zone, such as `{region}a`")),
            (Self::Google(_), None) if *origin == Origin::Create => Some("a new subnet needs its region, such as `us-east1`".to_owned()),
            (Self::Aws(Region { region, .. }), Some(zone)) if !zone.starts_with(&**region) && !zone.contains("-az") => Some(format!("`{zone}` is no Availability Zone of `{region}`")),
            (Self::Azure(_) | Self::Digitalocean(_), Some(place)) if let Some(region) = self.provider_scope().region.filter(|region| !place.eq_ignore_ascii_case(region)) =>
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
    pub subscription: azure::Name,
    pub resource_group: azure::Name,
    pub region: azure::Name,
    pub credential: Option<VariableName> = None,
}

#[record]
#[schemars(inline)]
pub struct CloudProject {
    pub project: ProviderName,
    pub credential: Option<VariableName> = None,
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

impl Mesh {
    pub fn provider_scope(&self) -> Option<ProviderScope<'_>> {
        match self {
            Self::Tailscale(Tailnet { tailnet, credential, .. }) => Some(ProviderAccount::Tailscale { tailnet }.scope(credential.as_ref(), None)),
            Self::Netbird(Netbird { endpoint, credential, .. }) => Some(ProviderAccount::Netbird { endpoint }.scope(credential.as_ref(), None)),
            Self::Wireguard(_) => None,
        }
    }

    pub fn identity(&self, within: &EnvironmentAddress) -> String {
        match self {
            Self::Tailscale(_) | Self::Netbird(_) => self.to_string(),
            Self::Wireguard(_) => format!("{self} of {within}"),
        }
    }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn host_bits(range: &IpNet) -> Option<String> { (*range != range.trunc()).then(|| format!("`{range}` has host bits set. Use `{}`", range.trunc())) }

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
