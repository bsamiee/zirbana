use core::{fmt, iter, net::IpAddr, ops::RangeFrom};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::{Either, Itertools};
use serde::{Deserialize, Deserializer, Serialize};
use serde_with::serde_as;
use uuid::Uuid;
use zirbana_accounts::{Comparison, Difference, Observation, Provider};

use super::{INTERNET, overlap};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Firewall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internet_gateway: Option<String>,
    pub subnets: Option<BTreeSet<IpNet>>,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub exposes_machines: bool,
    pub ingress: BTreeSet<IngressRule>,
    #[serde_as(as = "Vec<(_, _)>")]
    #[schemars(with = "Vec<(IngressRule, String)>")]
    pub blocked: BTreeMap<IngressRule, String>,
    pub unmanaged: BTreeSet<IngressRule>,
    pub undecoded: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub struct FirewallRequest<'input> {
    pub owner: Uuid,
    pub network: &'input str,
    pub subnets: BTreeMap<IpNet, &'input str>,
    pub private: BTreeSet<IpNet>,
    pub ingress: BTreeSet<IngressRule>,
    pub closes: bool,
}

impl zirbana_accounts::Resource for Firewall {
    type Change<'input> = FirewallRequest<'input>;
    type Request<'input> = FirewallRequest<'input>;

    fn compare(found: &Observation<Self>, wanted: &FirewallRequest<'_>, _: Provider, (): ()) -> Comparison {
        let held = &found.observed;
        let differences = [
            held.exposes_machines.then(|| Difference::new("exposesMachines", false, true)),
            (!held.exposes_machines && !held.covers(wanted.subnets.keys())).then(|| Difference::new("subnets", wanted.subnets.keys().collect::<Vec<_>>(), &held.subnets)),
            (!held.matches(wanted)).then(|| Difference::new("ingress", &wanted.ingress, &held.ingress)),
        ];
        Comparison { is_changing: !found.ready, differences: differences.into_iter().flatten().collect(), ..Comparison::default() }
    }
}

impl Firewall {
    pub fn new(
        owner: Option<Uuid>,
        subnets: Option<BTreeSet<IpNet>>,
        natives: impl IntoIterator<Item = NativeRule>,
        wanted: &BTreeSet<IngressRule>,
        mut precedence: impl FnMut(&IngressRule) -> Option<i32>,
    ) -> Self {
        let natives = natives.into_iter().collect::<Vec<_>>();
        let is_own = |native: &NativeRule| owner.is_some() && native.mark == owner;
        let denials = natives.iter().filter(|native| native.denies && !is_own(native)).collect::<Vec<_>>();
        let ahead = |place: i32| denials.iter().copied().filter(move |denial| denial.precedence <= place);
        let lists = denials.iter().map(|denial| &denial.list).collect::<BTreeSet<_>>();
        let obstacle = |rule: &IngressRule, place: i32| lists.iter().find_map(|list| rule.denial(ahead(place).filter(|denial| &denial.list == *list)));
        let is_cut = |rule: &IngressRule, native: &NativeRule| {
            let blocks = |denial: &NativeRule| denial.traffic.as_ref().is_none_or(|closed| closed.iter().any(|closed| closed.meets(rule)));
            ahead(native.precedence).filter(|denial| denial.list == native.list || !wanted.contains(rule)).any(blocks) || obstacle(rule, native.precedence).is_some()
        };
        let allows = natives.iter().filter(|native| !native.denies);
        let own = allows.clone().filter(|native| is_own(native)).sorted_by_key(|native| core::cmp::Reverse(native.precedence));
        let held = own.flat_map(|native| native.traffic.iter().flatten().map(move |rule| (*rule, native.precedence))).collect::<BTreeMap<_, _>>();
        let open = allows.filter(|native| !is_own(native)).flat_map(|native| native.traffic.iter().flatten().map(move |rule| (native, rule)));
        let (clear, cut): (Vec<_>, Vec<_>) = open.partition(|(native, rule)| !is_cut(rule, native));
        let unclear = natives.iter().filter(|native| native.denies || native.traffic.is_none()).chain(cut.into_iter().map(|(native, _)| native));
        let observed = Self {
            subnets,
            ingress: held.keys().copied().collect(),
            unmanaged: clear.into_iter().map(|(_, rule)| *rule).collect(),
            undecoded: unclear.map(|native| native.text.clone()).collect(),
            ..Self::default()
        };
        let planned = observed.missing(wanted).filter_map(|rule| Some((rule, precedence(&rule)?)));
        let blocked = planned.chain(held).filter_map(|(rule, place)| Some((rule, obstacle(&rule, place)?))).collect();
        Self { blocked, ..observed }
    }

    #[must_use]
    pub fn admits(&self, rule: &IngressRule) -> bool { self.is_open(rule) || self.ingress.contains(rule) && !self.blocked.contains_key(rule) }

    fn is_open(&self, rule: &IngressRule) -> bool { self.unmanaged.iter().any(|held| held.covers(rule)) }

    #[must_use]
    pub fn obstacle(&self, wanted: &BTreeSet<IngressRule>) -> Option<String> {
        wanted.iter().filter(|rule| !self.is_open(rule)).find_map(|rule| Some(format!("{rule} is closed by `{}`", self.blocked.get(rule)?)))
    }

    pub fn covers<'range>(&self, subnets: impl IntoIterator<Item = &'range IpNet>) -> bool {
        !self.exposes_machines && self.subnets.as_ref().is_none_or(|held| subnets.into_iter().all(|range| held.contains(range)))
    }

    fn missing<'rules>(&'rules self, wanted: &'rules BTreeSet<IngressRule>) -> impl Iterator<Item = IngressRule> + 'rules {
        wanted.difference(&self.ingress).filter(move |rule| !self.is_open(rule)).copied()
    }

    pub(crate) fn matches(&self, wanted: &FirewallRequest<'_>) -> bool { (!wanted.closes || self.ingress.is_subset(&wanted.ingress)) && self.missing(&wanted.ingress).next().is_none() }

    #[must_use]
    pub fn opens(&self, wanted: &FirewallRequest<'_>) -> BTreeSet<IngressRule> { self.missing(&wanted.ingress).collect() }

    #[must_use]
    pub fn closes(&self, wanted: &FirewallRequest<'_>) -> BTreeSet<IngressRule> { if wanted.closes { &self.ingress - &wanted.ingress } else { BTreeSet::new() } }

    #[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn managed(&self, wanted: &FirewallRequest<'_>) -> BTreeSet<IngressRule> {
        let retained = self.ingress.iter().filter(|rule| !wanted.closes || wanted.ingress.contains(rule));
        retained.copied().chain(self.missing(&wanted.ingress)).collect()
    }
}

#[derive(Debug, Clone)]
pub struct NativeRule {
    pub mark: Option<Uuid> = None,
    pub precedence: i32 = 0,
    pub denies: bool = false,
    pub list: Option<String> = None,
    pub traffic: Option<BTreeSet<IngressRule>>,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("{protocol} from {source}")]
pub struct IngressRule {
    pub protocol: Protocol,
    pub source: IpNet,
}

impl IngressRule {
    #[must_use]
    pub fn covers(&self, other: &Self) -> bool { self.protocol.covers(other.protocol) && self.source.contains(&other.source) }

    #[must_use]
    pub fn meets(&self, other: &Self) -> bool { self.protocol.shared(other.protocol).is_some() && overlap(&self.source, &other.source) }

    pub fn without(self, taken: &[Self]) -> impl Iterator<Item = Self> + '_ {
        let mut remaining = vec![self];
        iter::from_fn(move || {
            loop {
                let rule = remaining.pop()?;
                let Some(cut) = taken.iter().find(|cut| cut.meets(&rule)) else { return Some(rule) };
                let over = |protocol| Self { protocol, ..rule };
                match (rule.protocol, cut.protocol) {
                    _ if !cut.source.contains(&rule.source) => remaining.extend(rule.source.subnets(rule.source.prefix_len() + 1).into_iter().flatten().map(|source| Self { source, ..rule })),
                    (Protocol::Tcp(range), Protocol::Tcp(ports)) => remaining.extend(range.without(ports).map(Protocol::Tcp).map(over)),
                    (Protocol::Udp(range), Protocol::Udp(ports)) => remaining.extend(range.without(ports).map(Protocol::Udp).map(over)),
                    (Protocol::Any, Protocol::Tcp(_) | Protocol::Udp(_) | Protocol::Icmp) => remaining.extend([Protocol::Tcp(Ports::ALL), Protocol::Udp(Ports::ALL), Protocol::Icmp].map(over)),
                    _ => (),
                }
            }
        })
    }

    pub fn denial<'native>(&self, ahead: impl IntoIterator<Item = &'native NativeRule>) -> Option<String> {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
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
    pub fn covers(self, other: Self) -> bool { self.shared(other) == Some(other) }

    #[must_use]
    pub fn shared(self, other: Self) -> Option<Self> {
        let common = |held: Ports, ports: Ports| Ports::new(held.first.max(ports.first), held.last.min(ports.last)).ok();
        match (self, other) {
            (Self::Any, narrow) | (narrow, Self::Any) => Some(narrow),
            (Self::Tcp(held), Self::Tcp(ports)) => common(held, ports).map(Self::Tcp),
            (Self::Udp(held), Self::Udp(ports)) => common(held, ports).map(Self::Udp),
            (Self::Icmp, Self::Icmp) => Some(Self::Icmp),
            _ => None,
        }
    }

    #[must_use]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, schemars::JsonSchema)]
pub struct Ports {
    first: u16,
    last: u16,
}

impl Ports {
    pub const ALL: Self = Self { first: 0, last: u16::MAX };

    pub const fn new(first: u16, last: u16) -> Result<Self, &'static str> { if first <= last { Ok(Self { first, last }) } else { Err("the first port exceeds the last port") } }

    #[must_use]
    pub const fn first(self) -> u16 { self.first }

    #[must_use]
    pub const fn last(self) -> u16 { self.last }

    fn without(self, taken: Self) -> impl Iterator<Item = Self> {
        let below = taken.first.checked_sub(1).and_then(|last| Self::new(self.first, last).ok());
        let above = taken.last.checked_add(1).and_then(|first| Self::new(first, self.last).ok());
        [below, above].into_iter().flatten()
    }
}

impl<'de> Deserialize<'de> for Ports {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Bounds {
            first: u16,
            last: u16,
        }
        let Bounds { first, last } = Bounds::deserialize(deserializer)?;
        Self::new(first, last).map_err(serde::de::Error::custom)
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
