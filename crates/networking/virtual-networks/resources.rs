use core::fmt;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use zirbana_accounts::{Identity, Observation, Provider, Refusal, Standing};

use crate::topology::NetworkSpec;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const INTERNET: [IpNet; 2] = [IpNet::new_assert(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0), IpNet::new_assert(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::From, derive_more::TryInto, strum::EnumTryAs)]
#[serde(rename_all = "camelCase")]
pub enum Resource {
    Network(Network),
    Subnet(Subnet),
    Firewall(Firewall),
    NatGateway(NatGateway),
    Peering(Peering),
    IpForwarding(IpForwarding),
    RouteTable(RouteTable),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Pending,
    Active,
    Stale,
    Deleting,
}

const fn standing(refusal: Option<Refusal>, ready: bool, is_met: bool) -> Standing {
    match (refusal, ready, is_met) {
        (Some(refusal), ..) => Standing::Refused(refusal),
        (None, false, _) => Standing::Underway,
        (None, true, false) => Standing::Differs,
        (None, true, true) => Standing::Settled,
    }
}

const fn ending(state: State, failure: Option<&String>) -> Standing {
    match (state, failure) {
        (State::Deleting, Some(_)) => Standing::Settled,
        (State::Deleting, None) => Standing::Underway,
        _ => Standing::Differs,
    }
}

pub(crate) fn overlap(left: &IpNet, right: &IpNet) -> bool { left.contains(right) || right.contains(left) }

// --- [NETWORKS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Network {
    pub prefixes: BTreeSet<IpNet>,
    pub account: Option<String>,
    pub region: Option<String>,
    #[serde(default)]
    pub default: bool,
}

impl zirbana_accounts::Resource for Network {
    type Change<'input> = &'input NetworkSpec;
    type Request<'input> = &'input NetworkSpec;

    fn compare(found: &Observation<Self>, wanted: &&NetworkSpec, provider: Provider) -> Standing {
        let held = &found.observed.prefixes;
        let is_assigned = |range: &IpNet| wanted.ipv6 && range.addr().is_ipv6();
        let is_kept = held.iter().all(|range| is_assigned(range) || wanted.prefixes.iter().any(|wanted| wanted.contains(range)));
        let is_whole = (held.is_empty() || provider == Provider::Digitalocean || wanted.prefixes.is_subset(held)) && (!wanted.ipv6 || held.iter().any(is_assigned));
        standing((!is_kept).then_some(Refusal::Unsupported("its address ranges can grow and not shrink")), found.ready, is_whole)
    }

    fn removal(found: &Observation<Self>) -> Standing { standing(None, true, found.observed.default) }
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
    pub ipv6: bool,
    pub location: Option<&'input str>,
}

impl From<Segment<'_>> for &'static str {
    fn from(_: Segment<'_>) -> Self { "prefixes" }
}

impl zirbana_accounts::Resource for Subnet {
    type Change<'input> = Segment<'input>;
    type Request<'input> = Segment<'input>;

    fn compare(found: &Observation<Self>, wanted: &Segment<'_>, _: Provider) -> Standing {
        let held = [&found.location.region, &found.location.zone, &found.observed.location].into_iter().flatten().collect::<BTreeSet<_>>();
        let is_placed = held.is_empty() || wanted.location.is_none_or(|place| held.iter().any(|held| *held == place));
        let is_ranged = found.observed.prefixes.contains(&wanted.prefix);
        let refusal = (!is_ranged).then_some("its address range cannot change").or((!is_placed).then_some("it is in another zone or region, which cannot change")).map(Refusal::Unsupported);
        standing(refusal, found.ready, !wanted.ipv6 || found.observed.prefixes.iter().any(|range| range.addr().is_ipv6()))
    }

    fn removal(found: &Observation<Self>) -> Standing { standing(None, true, found.observed.default) }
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
        let state = found.observed.state;
        standing(None, state != State::Deleting, state == State::Active || state == State::Pending && !wanted.accepts)
    }

    fn removal(found: &Observation<Self>) -> Standing { ending(found.observed.state, found.failure.as_ref()) }
}

// --- [FIREWALLS]

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Firewall {
    pub subnets: Option<BTreeSet<IpNet>>,
    pub ingress: BTreeSet<IngressRule>,
    #[serde_as(as = "Vec<(_, _)>")]
    pub blocked: BTreeMap<IngressRule, String>,
    pub unmanaged: BTreeSet<IngressRule>,
    pub undecoded: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub struct Perimeter<'input> {
    pub network: &'input str,
    pub subnets: BTreeMap<IpNet, &'input str>,
    pub private: BTreeSet<IpNet>,
    pub ingress: BTreeSet<IngressRule>,
    pub closes: bool,
}

impl zirbana_accounts::Resource for Firewall {
    type Change<'input> = Perimeter<'input>;
    type Request<'input> = Perimeter<'input>;

    fn compare(found: &Observation<Self>, wanted: &Perimeter<'_>, provider: Provider) -> Standing {
        let held = &found.observed;
        let is_exposed = provider == Provider::Digitalocean && held.subnets.is_some();
        standing(None, found.ready, !is_exposed && held.covers(wanted.subnets.keys()) && held.opens(wanted).is_empty() && held.closes(wanted).is_empty())
    }
}

impl Firewall {
    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn new(owner: Option<uuid::Uuid>, subnets: Option<BTreeSet<IpNet>>, natives: impl IntoIterator<Item = NativeRule>, planned: impl IntoIterator<Item = (IngressRule, i32)>) -> Self {
        let (own, others): (Vec<_>, Vec<_>) = natives.into_iter().partition(|native| owner.is_some() && native.mark == owner);
        let (denials, admissions): (Vec<_>, Vec<_>) = others.into_iter().partition(|native| native.denies);
        let ahead = |place: i32| denials.iter().filter(move |denial| denial.precedence <= place);
        let lists = denials.iter().map(|denial| &denial.list).collect::<BTreeSet<_>>();
        let obstacle = |rule: &IngressRule, place: i32| lists.iter().find_map(|list| rule.denial(ahead(place).filter(|denial| &denial.list == *list)));
        let planned = planned.into_iter().collect::<BTreeMap<_, _>>();
        let is_cut = |rule: &IngressRule, native: &NativeRule| {
            let is_near = |denial: &&NativeRule| denial.list == native.list || !planned.contains_key(rule);
            let mut near = ahead(native.precedence).filter(is_near);
            near.any(|denial| denial.traffic.as_ref().is_none_or(|closed| closed.iter().any(|closed| closed.meets(rule)))) || obstacle(rule, native.precedence).is_some()
        };
        let (admitted, edited): (Vec<_>, Vec<_>) = own.into_iter().partition(|native| !native.denies && native.traffic.is_some());
        let (open, unclear): (Vec<_>, Vec<_>) = admissions.into_iter().partition(|native| native.traffic.as_ref().is_some_and(|rules| !rules.iter().any(|rule| is_cut(rule, native))));
        let held = admitted.into_iter().flat_map(|NativeRule { precedence, traffic, .. }| traffic.into_iter().flatten().map(move |rule| (rule, precedence)));
        let held = held.collect::<BTreeMap<_, _>>();
        Self {
            subnets,
            ingress: held.keys().copied().collect(),
            blocked: planned.into_iter().chain(held).collect::<BTreeMap<_, _>>().into_iter().filter_map(|(rule, place)| Some((rule, obstacle(&rule, place)?))).collect(),
            unmanaged: open.into_iter().filter_map(|native| native.traffic).flatten().collect(),
            undecoded: edited.into_iter().chain(unclear).chain(denials).map(|native| native.text).collect(),
        }
    }

    #[must_use]
    pub fn admits(&self, rule: &IngressRule) -> bool { self.is_open(rule) || self.ingress.contains(rule) && !self.blocked.contains_key(rule) }

    fn is_open(&self, rule: &IngressRule) -> bool { self.unmanaged.iter().any(|held| held.covers(rule)) }

    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn obstacle(&self, wanted: &BTreeSet<IngressRule>) -> Option<String> {
        wanted.iter().filter(|rule| !self.is_open(rule)).find_map(|rule| Some(format!("{rule} is closed by `{}`", self.blocked.get(rule)?)))
    }

    pub fn covers<'range>(&self, subnets: impl IntoIterator<Item = &'range IpNet>) -> bool { self.subnets.as_ref().is_none_or(|held| subnets.into_iter().all(|range| held.contains(range))) }

    pub(crate) fn opens(&self, wanted: &Perimeter<'_>) -> BTreeSet<IngressRule> { wanted.ingress.iter().filter(|rule| !self.ingress.contains(rule) && !self.is_open(rule)).copied().collect() }

    pub(crate) fn closes(&self, wanted: &Perimeter<'_>) -> BTreeSet<IngressRule> { if wanted.closes { &self.ingress - &wanted.ingress } else { BTreeSet::new() } }
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
pub(crate) struct NativeRule {
    pub mark: Option<uuid::Uuid> = None,
    pub precedence: i32 = 0,
    pub denies: bool = false,
    pub list: Option<String> = None,
    pub traffic: Option<BTreeSet<IngressRule>>,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[display("{protocol} from {source}")]
pub struct IngressRule {
    pub protocol: Protocol,
    pub source: IpNet,
}

impl IngressRule {
    #[must_use]
    pub fn covers(&self, other: &Self) -> bool { self.protocol.covers(other.protocol) && self.source.contains(&other.source) }

    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn denial<'native>(&self, ahead: impl Iterator<Item = &'native NativeRule>) -> Option<String> {
        let met = ahead.filter(|denial| denial.traffic.iter().flatten().any(|closed| closed.meets(self))).collect::<Vec<_>>();
        let is_closed = |part: Protocol| {
            let closed = met.iter().flat_map(|denial| &denial.traffic).flatten().filter(|closed| closed.protocol.covers(part));
            IpNet::aggregate(&closed.map(|closed| closed.source).collect()).iter().any(|source| source.contains(&self.source))
        };
        let edges = met.iter().flat_map(|denial| &denial.traffic).flatten().flat_map(|closed| match closed.protocol {
            Protocol::Tcp(ports) | Protocol::Udp(ports) => vec![ports.first, ports.last.saturating_add(1)],
            Protocol::Icmp | Protocol::Any => Vec::new(),
        });
        let edges = edges.collect::<BTreeSet<_>>();
        let split = |ports: Ports| edges.iter().copied().filter(move |edge| (ports.first..=ports.last).contains(edge)).chain([ports.first]).map(Ports::from);
        let parts = match self.protocol {
            Protocol::Tcp(ports) => split(ports).map(Protocol::Tcp).collect(),
            Protocol::Udp(ports) => split(ports).map(Protocol::Udp).collect(),
            Protocol::Icmp => vec![Protocol::Icmp],
            Protocol::Any => split(Ports::ALL).flat_map(|port| [Protocol::Tcp(port), Protocol::Udp(port)]).chain([Protocol::Icmp]).collect(),
        };
        parts.into_iter().all(is_closed).then(|| itertools::join(met.iter().map(|denial| &denial.text), " and "))
    }

    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn meets(&self, other: &Self) -> bool {
        let is_shared = match (self.protocol, other.protocol) {
            (Protocol::Tcp(held), Protocol::Tcp(ports)) | (Protocol::Udp(held), Protocol::Udp(ports)) => held.first <= ports.last && ports.first <= held.last,
            (held, protocol) => held.covers(protocol) || protocol.covers(held),
        };
        is_shared && overlap(&self.source, &other.source)
    }

    #[cfg(feature = "aws")]
    pub(crate) fn without(self, admitted: &Self) -> Vec<Self> {
        match (self.protocol, admitted.protocol) {
            _ if !self.meets(admitted) => vec![self],
            _ if !admitted.source.contains(&self.source) => {
                let halves = self.source.subnets(self.source.prefix_len() + 1).into_iter().flatten();
                halves.flat_map(|source| Self { source, ..self }.without(admitted)).collect()
            }
            (Protocol::Tcp(held), Protocol::Tcp(ports)) => held.without(ports).map(|left| Self { protocol: Protocol::Tcp(left), ..self }).collect(),
            (Protocol::Udp(held), Protocol::Udp(ports)) => held.without(ports).map(|left| Self { protocol: Protocol::Udp(left), ..self }).collect(),
            (Protocol::Any, Protocol::Tcp(_) | Protocol::Udp(_) | Protocol::Icmp) => {
                let parts = [Protocol::Tcp(Ports::ALL), Protocol::Udp(Ports::ALL), Protocol::Icmp];
                parts.into_iter().flat_map(|protocol| Self { protocol, ..self }.without(admitted)).collect()
            }
            _ => Vec::new(),
        }
    }

    #[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn read<'text>(protocol: &str, ports: impl IntoIterator<Item = &'text str>, sources: impl IntoIterator<Item = &'text str>) -> Option<BTreeSet<Self>> {
        let ports = ports.into_iter().map(|ports| ports.parse::<Ports>().ok()).collect::<Option<Vec<_>>>()?;
        let ports = if ports.is_empty() { vec![Ports::ALL] } else { ports };
        let protocols = ports.into_iter().map(|ports| Protocol::read(protocol, ports)).collect::<Option<Vec<_>>>()?.concat();
        let sources = sources.into_iter().map(|source| match source {
            "*" | "Internet" => Some(INTERNET.to_vec()),
            source => Some(vec![source.parse().or_else(|_| source.parse::<IpAddr>().map(IpNet::from)).ok()?.trunc()]),
        });
        let sources = sources.collect::<Option<Vec<_>>>()?.concat();
        Some(itertools::iproduct!(protocols, sources).map(|(admitted, source)| Self { protocol: admitted, source }).collect())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[display("tcp {_0}")]
    Tcp(Ports),
    #[display("udp {_0}")]
    Udp(Ports),
    #[display("icmp")]
    Icmp,
    #[display("any traffic")]
    Any,
}

impl Protocol {
    #[must_use]
    pub const fn covers(self, other: Self) -> bool {
        match (self, other) {
            (Self::Any, _) | (Self::Icmp, Self::Icmp) => true,
            (Self::Tcp(held), Self::Tcp(ports)) | (Self::Udp(held), Self::Udp(ports)) => held.first <= ports.first && held.last >= ports.last,
            _ => false,
        }
    }

    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn read(name: &str, ports: Ports) -> Option<Vec<Self>> {
        match (name.to_ascii_lowercase().as_str(), ports) {
            ("tcp" | "6", ports) => Some(vec![Self::Tcp(ports)]),
            ("udp" | "17", ports) => Some(vec![Self::Udp(ports)]),
            ("icmp" | "1" | "icmpv6" | "58", Ports::ALL) => Some(vec![Self::Icmp]),
            ("*" | "all" | "-1", Ports::ALL) => Some(vec![Self::Any]),
            ("*" | "all", ports) => Some(vec![Self::Tcp(ports), Self::Udp(ports)]),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Ports {
    pub first: u16,
    pub last: u16,
}

impl Ports {
    pub const ALL: Self = Self { first: 0, last: u16::MAX };

    #[cfg(feature = "aws")]
    fn without(self, taken: Self) -> impl Iterator<Item = Self> {
        let below = taken.first.checked_sub(1).map(|last| Self { last, ..self });
        let above = taken.last.checked_add(1).map(|first| Self { first, ..self });
        [below, above].into_iter().flatten().filter(|left| left.first <= left.last)
    }
}

impl From<u16> for Ports {
    fn from(port: u16) -> Self { Self { first: port, last: port } }
}

impl core::str::FromStr for Ports {
    type Err = core::num::ParseIntError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.split_once('-') {
            None if matches!(text, "" | "0" | "all" | "*") => Ok(Self::ALL),
            None => text.parse::<u16>().map(Self::from),
            Some((first, last)) => Ok(Self { first: first.parse()?, last: last.parse()? }),
        }
    }
}

impl fmt::Display for Ports {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self { first, last } if first == last => write!(line, "{first}"),
            Self { first, last } => write!(line, "{first}-{last}"),
        }
    }
}

// --- [OCCUPANTS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Occupant {
    #[display("machine {}", _0.id)]
    Machine(Identity),
    #[display("NAT gateway {_0}")]
    NatGateway(String),
    Other(String),
}

// --- [NAT_GATEWAYS]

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

    fn compare(found: &Observation<Self>, wanted: &Translation<'_>, provider: Provider) -> Standing {
        let held = &found.observed;
        let (is_active, is_left) = (held.state == State::Active, held.state == State::Stale);
        let is_around = |place: &Placement| place.network == wanted.network && place.subnet.as_deref().is_none_or(|subnet| subnet == wanted.subnet);
        let is_served = held.placements.iter().any(is_around) || held.placements.is_empty() && (!is_active || provider == Provider::Azure);
        let is_replaceable = provider == Provider::Google;
        let is_addressed = if is_replaceable { wanted.addresses.is_empty() || *wanted.addresses == held.addresses } else { wanted.addresses.is_subset(&held.addresses) };
        let is_other = !is_left && !is_served || is_active && !is_replaceable && !is_addressed;
        let refusal = is_other.then_some(Refusal::State("the NAT gateway belongs to another subnet or fixed address"));
        standing(refusal, is_active || is_left, !is_left && is_addressed && wanted.size.is_none_or(|size| held.size == Some(size)) && wanted.timeouts.or(held.timeouts) == held.timeouts)
    }

    fn removal(found: &Observation<Self>) -> Standing { ending(found.observed.state, found.failure.as_ref()) }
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
        let is_routed = |(destination, hop): (&IpNet, &Option<NextHop>)| match (table.at(*destination), hop) {
            (held, None) => held.is_none(),
            (held, Some(_)) => held.map_or(&table.inherited, |_| &table.routes).iter().any(|route| route.destination == *destination && route.ready && route.next_hop == *hop),
        };
        let is_kept = table.routes.iter().all(|route| !route.owned || wanted.routes.get(&route.destination) == Some(&route.next_hop));
        standing(None, found.ready, table.subnets.contains(wanted.subnet) && is_kept && wanted.routes.iter().all(is_routed))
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

    fn compare(found: &Observation<Self>, _: &Forwarder<'_>, _: Provider) -> Standing { standing(None, found.ready, found.observed.enabled) }

    fn removal(found: &Observation<Self>) -> Standing { standing(None, true, !found.observed.enabled) }
}
