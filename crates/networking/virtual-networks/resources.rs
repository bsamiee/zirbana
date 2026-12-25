use core::fmt;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Identity, Observation, Provider, Refusal, Standing};

use crate::topology::NetworkSpec;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::From, derive_more::TryInto, strum::EnumTryAs)]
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

impl State {
    const fn standing(&self) -> Standing {
        match self {
            Self::Pending => Standing::Underway,
            Self::Active => Standing::Settled,
            Self::Deleting | Self::Other(_) => Standing::Refused(Refusal::State("it is being deleted or has failed")),
        }
    }

    const fn removal(&self) -> Standing { if matches!(self, Self::Deleting) { Standing::Underway } else { Standing::Differs } }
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
        let is_within = held.iter().all(|range| wanted.prefixes.iter().any(|wanted| wanted.contains(range)));
        match () {
            () if !is_within => Standing::Refused(Refusal::Unsupported("its address ranges cannot change")),
            () if !found.ready => Standing::Underway,
            () if held.is_empty() || wanted.prefixes.is_subset(held) => Standing::Settled,
            () => Standing::Differs,
        }
    }
}

impl From<&NetworkSpec> for &'static str {
    fn from(_: &NetworkSpec) -> Self { "prefixes" }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subnet {
    pub network: String,
    pub prefixes: BTreeSet<IpNet>,
    pub location: Option<String>,
    pub default: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Segment<'input> {
    pub network: &'input str,
    pub prefix: IpNet,
    pub location: Option<&'input str>,
}

impl From<Segment<'_>> for &'static str {
    fn from(_: Segment<'_>) -> Self { "prefixes" }
}

impl zirbana_accounts::Resource for Subnet {
    type Change<'input> = Segment<'input>;
    type Request<'input> = Segment<'input>;

    fn compare(found: &Observation<Self>, wanted: &Segment<'_>, _: Provider) -> Standing {
        match () {
            () if !found.observed.prefixes.contains(&wanted.prefix) => Standing::Refused(Refusal::Unsupported("its address range cannot change")),
            () if !found.ready => Standing::Underway,
            () => Standing::Settled,
        }
    }

    fn removal(found: &Observation<Self>) -> Standing { if found.observed.default { Standing::Settled } else { Standing::Differs } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peering {
    pub network: String,
    pub remote: String,
    pub state: State,
}

#[derive(Debug, Clone, Copy)]
pub struct Connection<'input> {
    pub network: &'input str,
    pub remote: &'input str,
    pub peer: &'input Network,
    pub accepts: bool,
}

impl zirbana_accounts::Resource for Peering {
    type Change<'input> = Connection<'input>;
    type Request<'input> = Connection<'input>;

    fn compare(found: &Observation<Self>, wanted: &Connection<'_>, _: Provider) -> Standing {
        match (&found.observed.state, wanted.accepts) {
            (State::Pending, true) => Standing::Differs,
            (State::Pending, false) => Standing::Settled,
            (state, _) => state.standing(),
        }
    }

    fn removal(found: &Observation<Self>) -> Standing { found.observed.state.removal() }
}

// --- [INTERNET_ACCESS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Firewall {
    pub subnets: Option<BTreeSet<IpNet>>,
    pub ingress: BTreeSet<IngressRule>,
    pub unmanaged: BTreeSet<IngressRule>,
    pub undecoded: BTreeSet<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Perimeter<'input> {
    pub network: &'input str,
    pub subnets: BTreeMap<IpNet, &'input str>,
    pub open: BTreeSet<IngressRule>,
    pub close: BTreeSet<IngressRule>,
}

impl zirbana_accounts::Resource for Firewall {
    type Change<'input> = Perimeter<'input>;
    type Request<'input> = Perimeter<'input>;

    fn compare(found: &Observation<Self>, wanted: &Perimeter<'_>, _: Provider) -> Standing {
        let held = &found.observed;
        let is_met = held.covers(&wanted.subnets) && wanted.open.iter().all(|rule| held.admits(rule)) && wanted.close.is_disjoint(&held.ingress);
        match (is_met, found.ready) {
            (false, _) => Standing::Differs,
            (true, false) => Standing::Underway,
            (true, true) => Standing::Settled,
        }
    }
}

impl Firewall {
    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn new(owner: Option<Uuid>, subnets: Option<BTreeSet<IpNet>>, rules: impl IntoIterator<Item = (Option<Uuid>, Result<IngressRule, String>)>) -> Self {
        let mut firewall = Self { subnets, ..Self::default() };
        for (mark, rule) in rules {
            match rule {
                Ok(rule) if mark.is_some() && mark == owner => firewall.ingress.insert(rule),
                Ok(rule) => firewall.unmanaged.insert(rule),
                Err(text) => firewall.undecoded.insert(text),
            };
        }
        firewall
    }

    #[must_use]
    pub fn admits(&self, rule: &IngressRule) -> bool { self.ingress.contains(rule) || self.unmanaged.iter().any(|held| held.covers(rule)) }

    pub(crate) fn covers(&self, subnets: &BTreeMap<IpNet, &str>) -> bool { self.subnets.as_ref().is_some_and(|held| subnets.keys().all(|range| held.contains(range))) }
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

#[derive(Debug, Clone, Copy)]
pub struct Translation<'input> {
    pub network: &'input str,
    pub subnet: &'input str,
    pub size: Option<NonZero<u64>>,
    pub addresses: &'input BTreeSet<Ipv4Addr>,
    pub timeouts: TimeoutSeconds,
}

impl zirbana_accounts::Resource for NatGateway {
    type Change<'input> = Translation<'input>;
    type Request<'input> = Translation<'input>;

    fn compare(found: &Observation<Self>, wanted: &Translation<'_>, _: Provider) -> Standing {
        let held = &found.observed;
        let is_served = held.placements.iter().any(|place| place.network == wanted.network && place.subnet.as_deref().is_none_or(|subnet| subnet == wanted.subnet));
        let is_alike = wanted.size.is_none_or(|size| held.size == Some(size)) && wanted.timeouts.or(held.timeouts) == held.timeouts;
        match () {
            () if !is_served || !wanted.addresses.is_subset(&held.addresses) => Standing::Refused(Refusal::State("the NAT gateway belongs to another subnet or fixed address")),
            () if held.state == State::Active && !is_alike => Standing::Differs,
            () => held.state.standing(),
        }
    }

    fn removal(found: &Observation<Self>) -> Standing { found.observed.state.removal() }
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

#[derive(Debug, Clone)]
pub struct Routing<'input> {
    pub network: &'input str,
    pub subnet: &'input str,
    pub routes: BTreeMap<IpNet, Option<NextHop>>,
    pub members: Vec<&'input Machine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub identity: Identity,
    pub zone: Option<String>,
}

impl zirbana_accounts::Resource for RouteTable {
    type Change<'input> = Routing<'input>;
    type Request<'input> = Routing<'input>;

    fn compare(found: &Observation<Self>, wanted: &Routing<'_>, _: Provider) -> Standing {
        let table = &found.observed;
        let leads = |routes: &BTreeSet<Route>, destination: &IpNet, hop: &NextHop| routes.iter().any(|route| route.destination == *destination && route.ready && route.next_hop.as_ref() == Some(hop));
        let is_routed = |(destination, hop): (&IpNet, &Option<NextHop>)| match (table.at(*destination), hop) {
            (Some(_), Some(hop)) => leads(&table.routes, destination, hop),
            (None, Some(hop)) => leads(&table.inherited, destination, hop),
            (held, None) => held.is_none(),
        };
        let is_met = table.subnets.contains(wanted.subnet) && wanted.routes.iter().all(is_routed) && table.routes.iter().all(|route| !route.owned || wanted.routes.contains_key(&route.destination));
        if found.ready && is_met { Standing::Settled } else { Standing::Differs }
    }
}

impl RouteTable {
    #[must_use]
    pub fn at(&self, destination: IpNet) -> Option<&Route> { self.routes.iter().find(|route| route.destination == destination) }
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

#[derive(Debug, Clone, Copy)]
pub struct Forwarder<'input> {
    pub network: &'input str,
    pub subnet: &'input str,
    pub machine: &'input Machine,
}

impl zirbana_accounts::Resource for IpForwarding {
    type Change<'input> = Forwarder<'input>;
    type Request<'input> = Forwarder<'input>;

    fn compare(found: &Observation<Self>, _: &Forwarder<'_>, _: Provider) -> Standing {
        match (found.observed.enabled, &found.owner) {
            (true, _) => Standing::Settled,
            (false, Some(_)) => Standing::Differs,
            (false, None) => Standing::Refused(Refusal::Unsupported("the machine forwards traffic from its creation alone")),
        }
    }

    fn removal(found: &Observation<Self>) -> Standing { if found.observed.enabled { Standing::Differs } else { Standing::Settled } }
}
