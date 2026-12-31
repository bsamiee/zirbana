use core::{cmp::Reverse, fmt, iter, net::IpAddr, num::NonZero, ops::RangeFrom};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay, serde_as};
use uuid::Uuid;
use zirbana_accounts::{Comparison, Difference, Observation, Refusal};

use super::{INTERNET, overlap};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Firewall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internet_gateway: Option<String>,
    pub subnets: Option<BTreeSet<IpNet>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub guards: BTreeMap<IpNet, String>,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub exposes_machines: bool,
    pub ingress: BTreeSet<IngressRule>,
    #[serde_as(as = "Vec<(_, _)>")]
    #[schemars(with = "Vec<(IngressRule, String)>")]
    pub blocked: BTreeMap<IngressRule, String>,
    pub unmanaged: BTreeSet<IngressRule>,
    pub undecoded: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FirewallRequest<'input> {
    pub owner: Uuid,
    pub network: &'input str,
    pub subnets: BTreeMap<IpNet, &'input str> = BTreeMap::new(),
    pub private: BTreeSet<IpNet> = BTreeSet::new(),
    pub ingress: BTreeSet<IngressRule>,
    pub internet: bool = false,
    pub closes: bool = false,
}

impl zirbana_accounts::Resource for Firewall {
    type Change<'input> = FirewallRequest<'input>;
    type Request<'input> = FirewallRequest<'input>;

    const KIND: &'static str = "firewall";

    fn compare(found: &Observation<Self>, wanted: &FirewallRequest<'_>, (): ()) -> Comparison {
        let (held, obstacle) = (&found.observed, found.observed.obstacle(wanted));
        let differences = [
            obstacle.as_ref().map(|reason| Difference::new("obstacle", None::<&str>, reason)),
            held.exposes_machines.then(|| Difference::new("exposesMachines", false, true)),
            (!held.covers(wanted.subnets.keys()) && found.owner.is_none()).then(|| Difference::new("firewall", true, false)),
            (wanted.internet && held.internet_gateway.is_none()).then(|| Difference::new("internetGateway", true, false)),
            (!held.exposes_machines && !held.covers(wanted.subnets.keys())).then(|| Difference::new("subnets", wanted.subnets.keys().collect::<Vec<_>>(), &held.subnets)),
            (!held.matches(wanted)).then(|| Difference::new("ingress", &wanted.ingress, &held.ingress)),
        ];
        let refusal = obstacle.map(|_| Refusal::State("another owner closes what it opens"));
        Comparison { refusal, is_changing: !found.is_ready(), differences: differences.into_iter().flatten().collect() }
    }
}

impl Firewall {
    pub fn read(owner: Option<Uuid>, rules: impl IntoIterator<Item = NativeRule>, desired: &BTreeSet<IngressRule>, mut precedence: impl FnMut(&IngressRule) -> Option<i32>) -> Self {
        let rules = rules.into_iter().collect_vec();
        let is_own = |rule: &NativeRule| owner.is_some() && rule.mark == owner;
        let denials = rules.iter().filter(|rule| rule.verdict == Verdict::Deny && !is_own(rule)).collect_vec();
        let ahead = |place: i32| denials.iter().copied().filter(move |denial| denial.precedence <= place);
        let lists = denials.iter().map(|denial| &denial.list).collect::<BTreeSet<_>>();
        let obstacle = |rule: &IngressRule, place: i32| lists.iter().find_map(|list| rule.denial(ahead(place).filter(|denial| &denial.list == *list)));
        let is_cut = |rule: &IngressRule, native: &NativeRule| {
            let blocks = |denial: &NativeRule| denial.traffic.as_ref().is_none_or(|closed| closed.iter().any(|closed| closed.meets(rule)));
            ahead(native.precedence).filter(|denial| denial.list == native.list || !desired.contains(rule)).any(blocks) || obstacle(rule, native.precedence).is_some()
        };
        let (own, others): (Vec<_>, Vec<_>) = rules.iter().filter(|rule| rule.verdict == Verdict::Allow).partition(|rule| is_own(rule));
        let own = own.into_iter().sorted_by_key(|rule| Reverse(rule.precedence));
        let opened = own.flat_map(|native| native.traffic.iter().flatten().map(move |rule| (*rule, native.precedence))).collect::<BTreeMap<_, _>>();
        let open = others.into_iter().flat_map(|native| native.traffic.iter().flatten().map(move |rule| (native, rule)));
        let (clear, cut): (Vec<_>, Vec<_>) = open.partition(|(native, rule)| !is_cut(rule, native));
        let unclear = rules.iter().filter(|rule| rule.verdict != Verdict::Allow || rule.traffic.is_none()).chain(cut.into_iter().map(|(native, _)| native));
        let observed = Self {
            ingress: opened.keys().copied().collect(),
            unmanaged: clear.into_iter().map(|(_, rule)| *rule).collect(),
            undecoded: unclear.map(|rule| rule.text.clone()).collect(),
            ..Self::default()
        };
        let planned = observed.missing(desired).filter_map(|rule| Some((rule, precedence(&rule)?)));
        let blocked = planned.chain(opened).filter_map(|(rule, place)| Some((rule, obstacle(&rule, place)?))).collect();
        Self { blocked, ..observed }
    }

    pub fn across(parts: impl IntoIterator<Item = Self>) -> Self {
        let parts = parts.into_iter().collect_vec();
        let unmanaged = parts.iter().map(|part| part.unmanaged.clone()).reduce(|left, right| &left & &right).unwrap_or_default();
        let partial = parts.iter().flat_map(|part| part.unmanaged.difference(&unmanaged)).map(|rule| format!("{rule} in a part of the network"));
        let undecoded = parts.iter().flat_map(|part| &part.undecoded).cloned().chain(partial).collect();
        Self {
            ingress: parts.iter().flat_map(|part| &part.ingress).copied().collect(),
            blocked: parts.iter().flat_map(|part| &part.blocked).map(|(rule, reason)| (*rule, reason.clone())).collect(),
            unmanaged,
            undecoded,
            ..Self::default()
        }
    }

    pub fn admits(&self, rule: &IngressRule) -> bool { self.is_open(rule) || self.ingress.iter().any(|open| open.covers(rule) && !self.blocked.contains_key(open)) }

    fn is_open(&self, rule: &IngressRule) -> bool { self.unmanaged.iter().any(|open| open.covers(rule)) }

    pub(crate) fn obstacle(&self, request: &FirewallRequest<'_>) -> Option<String> {
        let guarded = request.subnets.keys().find_map(|range| Some(format!("{} stands in front of {range}", self.guards.get(range)?)));
        let closed = |rule: &IngressRule| Some(format!("{rule} is closed by `{}`", self.blocked.get(rule).filter(|_| !self.is_open(rule))?));
        guarded.or_else(|| request.ingress.iter().find_map(closed)).filter(|_| !request.closes)
    }

    pub fn covers<'range>(&self, subnets: impl IntoIterator<Item = &'range IpNet>) -> bool {
        !self.exposes_machines && self.subnets.as_ref().is_none_or(|guarded| subnets.into_iter().all(|range| guarded.contains(range)))
    }

    fn missing<'rules>(&'rules self, desired: &'rules BTreeSet<IngressRule>) -> impl Iterator<Item = IngressRule> + 'rules {
        desired.difference(&self.ingress).filter(move |rule| !self.is_open(rule)).copied()
    }

    pub(crate) fn matches(&self, request: &FirewallRequest<'_>) -> bool { self.closes(request).is_empty() && self.missing(&request.ingress).next().is_none() }

    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn opens(&self, request: &FirewallRequest<'_>) -> BTreeSet<IngressRule> { self.missing(&request.ingress).collect() }

    pub(crate) fn closes(&self, request: &FirewallRequest<'_>) -> BTreeSet<IngressRule> { if request.closes { &self.ingress - &request.ingress } else { BTreeSet::new() } }

    #[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn managed(&self, request: &FirewallRequest<'_>) -> BTreeSet<IngressRule> { &(&self.ingress - &self.closes(request)) | &self.opens(request) }
}

// --- [ACCESS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InternetAccess {
    pub operators: BTreeSet<IngressRule>,
    pub desired: BTreeSet<IngressRule>,
    pub ready: bool,
    pub observed: Firewall,
}

impl InternetAccess {
    pub fn admits_operators(&self, port: NonZero<u16>) -> bool {
        let login = Protocol::Tcp(port.get().into());
        self.operators.iter().filter(|rule| rule.protocol.covers(login)).all(|rule| self.is_open(rule))
    }

    pub fn shuts_out(&self, caller: IpAddr, port: NonZero<u16>) -> bool {
        let login = IngressRule { protocol: Protocol::Tcp(port.get().into()), source: caller.to_canonical().into() };
        let closed = Firewall { ingress: self.desired.clone(), ..self.observed.clone() };
        self.observed.admits(&login) && !closed.admits(&login)
    }

    pub fn effective(&self, recorded: Option<&BTreeSet<IngressRule>>) -> BTreeSet<IngressRule> {
        let covered = recorded.unwrap_or(&self.desired).difference(&self.observed.ingress).filter(|rule| self.observed.admits(rule));
        self.observed.ingress.iter().chain(covered).copied().collect()
    }

    fn is_open(&self, rule: &IngressRule) -> bool { self.ready && self.observed.admits(rule) }
}

impl fmt::Display for InternetAccess {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { operators, desired, observed, .. } = self;
        let is_login = |rule: &&IngressRule| operators.iter().any(|operator| rule.protocol.covers(operator.protocol));
        let others = observed.unmanaged.iter().filter(is_login).map(|rule| rule.source).filter(|source| operators.iter().all(|rule| !rule.source.contains(source))).collect::<BTreeSet<_>>();
        let sources = operators.iter().map(|rule| rule.source).chain(others.iter().copied()).unique().join(", ");
        writeln!(out, "SSH answers {}", if sources.is_empty() { "private addresses alone" } else { &sources })?;
        others.iter().try_for_each(|source| writeln!(out, "  another owner opened SSH to {source}"))?;
        desired.iter().try_for_each(|rule| writeln!(out, "  {} {rule}", if self.is_open(rule) { "keep" } else { "open" }))?;
        observed.ingress.difference(desired).try_for_each(|rule| writeln!(out, "  close {rule}"))?;
        observed.unmanaged.difference(desired).try_for_each(|rule| writeln!(out, "  keep {rule}, opened by another owner"))?;
        observed.undecoded.iter().try_for_each(|rule| writeln!(out, "  keep `{rule}` of another owner. It can change who reaches SSH"))
    }
}

// --- [NATIVE_RULES]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Verdict {
    #[default]
    Allow,
    Deny,
    Inspect,
    Next,
}

#[derive(Debug, Clone)]
pub struct NativeRule {
    pub mark: Option<Uuid> = None,
    pub precedence: i32 = 0,
    pub verdict: Verdict = Verdict::Allow,
    pub list: Option<String> = None,
    pub traffic: Option<BTreeSet<IngressRule>>,
    pub text: String,
}

impl NativeRule {
    pub fn evaluated(lists: impl IntoIterator<Item = impl IntoIterator<Item = Self>>) -> impl Iterator<Item = Self> {
        let effective = lists.into_iter().scan(Vec::new(), |decided: &mut Vec<IngressRule>, list| {
            let list = list.into_iter().collect_vec();
            let skipping = list.iter().position(|rule| rule.verdict == Verdict::Next && rule.traffic.is_none());
            let left = list.into_iter().enumerate().scan(decided.clone(), |taken, (place, rule)| {
                let left = rule.traffic.as_ref().map(|traffic| traffic.iter().flat_map(|part| part.without(taken)).collect::<BTreeSet<_>>());
                let is_spent = left.as_ref().zip(rule.traffic.as_ref()).is_some_and(|(left, traffic)| left.is_empty() && !traffic.is_empty());
                let is_certain = rule.verdict != Verdict::Allow || skipping.is_none_or(|skipping| place < skipping);
                taken.extend(left.iter().flatten());
                Some((!is_spent && rule.verdict != Verdict::Next).then(|| Self { traffic: left.filter(|_| is_certain), ..rule }))
            });
            let left = left.flatten().collect_vec();
            decided.extend(left.iter().flat_map(|rule| rule.traffic.iter().flatten()));
            Some(left)
        });
        effective.flatten().map(|rule| if rule.verdict == Verdict::Inspect { Self { traffic: None, ..rule } } else { rule })
    }
}

// --- [INGRESS_RULES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("{protocol} from {source}")]
pub struct IngressRule {
    pub protocol: Protocol,
    pub source: IpNet,
}

impl IngressRule {
    pub fn covers(&self, other: &Self) -> bool { self.protocol.covers(other.protocol) && self.source.contains(&other.source) }

    pub(crate) fn meets(&self, other: &Self) -> bool { self.protocol.shared(other.protocol).is_some() && overlap(&self.source, &other.source) }

    pub fn without(self, taken: &[Self]) -> impl Iterator<Item = Self> + use<> { taken.iter().fold(vec![self], |left, cut| left.into_iter().flat_map(|rule| rule.minus(cut)).collect()).into_iter() }

    fn minus(self, cut: &Self) -> Vec<Self> {
        match self.source.subnets(self.source.prefix_len() + 1) {
            _ if !cut.meets(&self) => vec![self],
            Ok(halves) if !cut.source.contains(&self.source) => halves.flat_map(|source| Self { source, ..self }.minus(cut)).collect(),
            Ok(_) | Err(_) => self.protocol.minus(cut.protocol).into_iter().map(|protocol| Self { protocol, ..self }).collect(),
        }
    }

    pub(crate) fn denial<'native>(&self, ahead: impl IntoIterator<Item = &'native NativeRule>) -> Option<String> {
        let met = ahead.into_iter().filter(|denial| denial.traffic.iter().flatten().any(|closed| closed.meets(self))).collect::<Vec<_>>();
        let closed = met.iter().flat_map(|denial| &denial.traffic).flatten().copied().collect::<Vec<_>>();
        self.without(&closed).next().is_none().then(|| itertools::join(met.iter().map(|denial| &denial.text), " and "))
    }

    pub fn read<'text>(name: &str, ports: impl IntoIterator<Item = &'text str>, sources: impl IntoIterator<Item = &'text str>) -> Option<BTreeSet<Self>> {
        let ports = ports.into_iter().flat_map(|ports| ports.split(',')).map(|ports| ports.trim().parse::<Ports>().ok());
        let protocols = ports.pad_using(1, |_| Some(Ports::ALL)).map(|ports| Protocol::read(name, ports?)).collect::<Option<Vec<_>>>()?;
        let sources = sources.into_iter().flat_map(|source| match source.trim() {
            "*" => Either::Left(INTERNET.into_iter().map(Some)),
            source => Either::Right(iter::once(source.parse().or_else(|_| source.parse::<IpAddr>().map(IpNet::from)).ok().map(|range| range.trunc()))),
        });
        let sources = sources.collect::<Option<Vec<_>>>()?;
        Some(itertools::iproduct!(protocols.into_iter().flatten(), sources.iter().copied()).map(|(protocol, source)| Self { protocol, source }).collect())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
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
    pub fn covers(self, other: Self) -> bool { self.shared(other) == Some(other) }

    fn shared(self, other: Self) -> Option<Self> {
        let common = |held: Ports, ports: Ports| Ports::new(held.first.max(ports.first), held.last.min(ports.last)).ok();
        match (self, other) {
            (Self::Any, narrow) | (narrow, Self::Any) => Some(narrow),
            (Self::Tcp(held), Self::Tcp(ports)) => common(held, ports).map(Self::Tcp),
            (Self::Udp(held), Self::Udp(ports)) => common(held, ports).map(Self::Udp),
            (Self::Icmp, Self::Icmp) => Some(Self::Icmp),
            _ => None,
        }
    }

    pub(crate) fn parts(self) -> Vec<Self> { if self == Self::Any { vec![Self::Tcp(Ports::ALL), Self::Udp(Ports::ALL), Self::Icmp] } else { vec![self] } }

    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) const fn wire(self) -> (Option<&'static str>, Option<Ports>) {
        match self {
            Self::Tcp(ports) => (Some("tcp"), Some(ports)),
            Self::Udp(ports) => (Some("udp"), Some(ports)),
            Self::Icmp => (Some("icmp"), None),
            Self::Any => (None, None),
        }
    }

    fn minus(self, cut: Self) -> Vec<Self> {
        match (self, cut) {
            _ if self.shared(cut).is_none() => vec![self],
            (Self::Tcp(ports), Self::Tcp(taken)) => ports.without(taken).map(Self::Tcp).collect(),
            (Self::Udp(ports), Self::Udp(taken)) => ports.without(taken).map(Self::Udp).collect(),
            (Self::Any, Self::Tcp(_) | Self::Udp(_) | Self::Icmp) => self.parts().into_iter().flat_map(|part| part.minus(cut)).collect(),
            _ => Vec::new(),
        }
    }

    pub fn read(name: &str, ports: Ports) -> Option<Vec<Self>> {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr, schemars::JsonSchema)]
#[schemars(with = "String")]
pub struct Ports {
    first: u16,
    last: u16,
}

impl Ports {
    pub const ALL: Self = Self { first: 0, last: u16::MAX };

    pub const fn new(first: u16, last: u16) -> Result<Self, &'static str> { if first <= last { Ok(Self { first, last }) } else { Err("the first port exceeds the last port") } }

    pub const fn first(self) -> u16 { self.first }

    pub const fn last(self) -> u16 { self.last }

    fn without(self, taken: Self) -> impl Iterator<Item = Self> {
        let below = taken.first.checked_sub(1).and_then(|last| Self::new(self.first, last).ok());
        let above = taken.last.checked_add(1).and_then(|first| Self::new(first, self.last).ok());
        [below, above].into_iter().flatten()
    }
}

impl From<RangeFrom<u16>> for Ports {
    fn from(range: RangeFrom<u16>) -> Self { Self { first: range.start, ..Self::ALL } }
}

impl From<u16> for Ports {
    fn from(port: u16) -> Self { Self { first: port, last: port } }
}

impl core::str::FromStr for Ports {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let port = |value: &str| value.trim().parse().map_err(|_| "expected a port number");
        match text.split_once('-') {
            None if matches!(text, "all" | "*") => Ok(Self::ALL),
            None => port(text).map(Self::from),
            Some((first, last)) => Self::new(port(first)?, port(last)?),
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
