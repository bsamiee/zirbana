use core::fmt;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::collections::BTreeSet;

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Observation, Provider, Refusal, Standing};

use crate::topology::NetworkSpec;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::From, strum::EnumTryAs)]
#[serde(rename_all = "camelCase")]
pub enum Resource {
    Network(Network),
    Subnet(Subnet),
    Firewall(Firewall),
    Ingress(IngressRule),
    NatGateway(NatGateway),
    Peering(Peering),
    IpForwarding(IpForwarding),
    RouteTable(RouteTable),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Pending,
    Active,
    Deleting,
    Other(String),
}

// --- [NETWORKS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Network {
    pub prefixes: BTreeSet<IpNet>,
    pub account: Option<String>,
    pub region: Option<String>,
}

impl zirbana_accounts::Resource for Network {
    type Change<'input> = &'input NetworkSpec;
    type Request<'input> = &'input NetworkSpec;

    fn compare(found: &Observation<Self>, wanted: &&NetworkSpec, _: Provider) -> Standing {
        let held = &found.observed.prefixes;
        match (held.is_subset(&wanted.prefixes), wanted.prefixes.is_subset(held)) {
            (false, _) => Standing::Refused(Refusal::Unsupported("its address ranges cannot change")),
            (true, true) => Standing::Settled,
            (true, false) => Standing::Differs,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subnet {
    pub network: String,
    pub prefixes: BTreeSet<IpNet>,
    pub location: Option<String>,
    pub default: bool,
}

impl zirbana_accounts::Resource for Subnet {
    type Change<'input> = &'input Self;
    type Request<'input> = &'input Self;

    fn compare(found: &Observation<Self>, wanted: &&Self, _: Provider) -> Standing {
        if wanted.prefixes.is_subset(&found.observed.prefixes) { Standing::Settled } else { Standing::Refused(Refusal::Unsupported("its address range cannot change")) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peering {
    pub network: String,
    pub remote: String,
    pub state: State,
}

impl zirbana_accounts::Resource for Peering {
    type Change<'input> = ();
    type Request<'input> = &'input Self;

    fn compare(_: &Observation<Self>, (): &(), _: Provider) -> Standing { Standing::Settled }
}

// --- [INTERNET_ACCESS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Firewall {
    pub network: Option<String>,
    pub ingress: BTreeSet<IngressRule>,
    pub unmanaged: BTreeSet<IngressRule>,
    pub undecoded: BTreeSet<String>,
}

impl Firewall {
    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn new(network: Option<String>, rules: impl IntoIterator<Item = (bool, Result<IngressRule, String>)>) -> Self {
        let mut firewall = Self { network, ..Self::default() };
        for (is_own, rule) in rules {
            match rule {
                Ok(rule) if is_own => firewall.ingress.insert(rule),
                Ok(rule) => firewall.unmanaged.insert(rule),
                Err(text) => firewall.undecoded.insert(text),
            };
        }
        firewall
    }

    #[must_use]
    pub fn admits(&self, rule: &IngressRule) -> bool { self.ingress.iter().chain(&self.unmanaged).any(|held| held.covers(rule)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[display("{protocol}{ports} from {source}")]
pub struct IngressRule {
    pub protocol: Protocol,
    pub ports: Ports,
    pub source: IpNet,
}

impl IngressRule {
    pub(crate) fn canonical(self) -> Self { Self { source: self.source.trunc(), ..self } }

    #[must_use]
    pub fn covers(&self, other: &Self) -> bool {
        (self.protocol == Protocol::Any || self.protocol == other.protocol) && self.ports.first <= other.ports.first && self.ports.last >= other.ports.last && self.source.contains(&other.source)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display, derive_more::FromStr)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Protocol {
    Tcp,
    Udp,
    Icmp,
    Any,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Ports {
    pub first: u16,
    pub last: u16,
}

impl Ports {
    pub const ALL: Self = Self { first: 0, last: u16::MAX };

    #[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn read(text: &str) -> Option<Self> {
        match text.split_once('-') {
            None if matches!(text, "" | "0" | "all" | "*") => Some(Self::ALL),
            None => text.parse::<u16>().ok().map(Self::from),
            Some((first, last)) => Some(Self { first: first.parse().ok()?, last: last.parse().ok()? }),
        }
    }
}

impl From<u16> for Ports {
    fn from(port: u16) -> Self { Self { first: port, last: port } }
}

impl fmt::Display for Ports {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            &Self::ALL => Ok(()),
            Self { first, last } if first == last => write!(line, " {first}"),
            Self { first, last } => write!(line, " {first}-{last}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NatGateway {
    pub state: State,
    pub size: Option<NonZero<u64>>,
    pub placements: BTreeSet<Placement>,
    pub addresses: BTreeSet<Ipv4Addr>,
    pub timeouts: TimeoutSeconds,
}

impl zirbana_accounts::Resource for NatGateway {
    type Change<'input> = &'input Self;
    type Request<'input> = &'input Self;

    fn compare(found: &Observation<Self>, wanted: &&Self, _: Provider) -> Standing {
        let held = &found.observed;
        let serves = |place: &Placement| wanted.placements.iter().any(|asked| asked.network == place.network && (place.subnet.is_none() || place.subnet == asked.subnet));
        match () {
            () if !held.placements.iter().any(serves) || !wanted.addresses.is_subset(&held.addresses) =>
                Standing::Refused(Refusal::State("the NAT gateway belongs to another subnet or fixed address")),
            () if wanted.size.is_none_or(|size| held.size == Some(size)) && wanted.timeouts.or(held.timeouts) == held.timeouts => Standing::Settled,
            () => Standing::Differs,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Placement {
    #[serde(alias = "vpc_uuid")]
    pub network: String,
    #[serde(default, alias = "subnet_uuid")]
    pub subnet: Option<String>,
    #[serde(default, alias = "default_gateway")]
    pub default_gateway: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimeoutSeconds {
    #[serde(alias = "tcp_timeout_seconds")]
    pub tcp: Option<NonZero<u32>>,
    #[serde(alias = "udp_timeout_seconds")]
    pub udp: Option<NonZero<u32>>,
    #[serde(alias = "icmp_timeout_seconds")]
    pub icmp: Option<NonZero<u32>>,
}

impl TimeoutSeconds {
    #[must_use]
    pub fn or(self, held: Self) -> Self { Self { tcp: self.tcp.or(held.tcp), udp: self.udp.or(held.udp), icmp: self.icmp.or(held.icmp) } }
}

// --- [ROUTES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteTable {
    pub network: String,
    pub subnets: BTreeSet<String>,
    pub routes: BTreeSet<Route>,
    pub inherited: BTreeSet<Route>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Route {
    pub destination: IpNet,
    pub id: String,
    pub next_hop: Option<NextHop>,
    pub owned: bool,
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, strum::EnumTryAs)]
#[serde(rename_all = "camelCase")]
pub enum NextHop {
    Address(IpAddr),
    Interface(String),
    InternetGateway(String),
    Machine(String),
    NatGateway(String),
    Peering(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpForwarding {
    pub network: String,
    pub enabled: bool,
    pub next_hops: BTreeSet<NextHop>,
}
