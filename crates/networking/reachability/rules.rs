use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use core::ops::RangeFrom;
use core::str::FromStr;
use core::{fmt, iter};
use std::collections::BTreeSet;

use ipnet::IpNet;
use itertools::{Either, Itertools, iproduct};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

// --- [VALUES] --------------------------------------------------------------------------

pub const INTERNET: [IpNet; 2] = [IpNet::new_assert(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0), IpNet::new_assert(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RULES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display("{protocol} from {source}")]
pub struct IngressRule {
    pub protocol: Protocol,
    pub source: IpNet,
}

impl IngressRule {
    pub fn covers(&self, other: &Self) -> bool { self.protocol.covers(other.protocol) && self.source.contains(&other.source) }

    pub fn meets(&self, other: &Self) -> bool { self.protocol.meets(other.protocol) && overlap(&self.source, &other.source) }

    pub fn without(self, taken: &[Self]) -> impl Iterator<Item = Self> + use<> { taken.iter().fold(vec![self], |left, cut| left.into_iter().flat_map(|rule| rule.minus(cut)).collect()).into_iter() }

    fn minus(self, cut: &Self) -> Vec<Self> {
        match self.source.subnets(self.source.prefix_len() + 1) {
            _ if !cut.meets(&self) => vec![self],
            Ok(halves) if !cut.source.contains(&self.source) => halves.flat_map(|source| Self { source, ..self }.minus(cut)).collect(),
            Ok(_) | Err(_) => self.protocol.without([cut.protocol]).into_iter().map(|protocol| Self { protocol, ..self }).collect(),
        }
    }

    pub fn read<'text>(name: &str, ports: impl IntoIterator<Item = &'text str>, sources: impl IntoIterator<Item = &'text str>) -> Option<BTreeSet<Self>> {
        let protocols = Protocol::read(name, ports)?;
        let sources = sources.into_iter().flat_map(|source| match source.trim() {
            "*" => Either::Left(INTERNET.into_iter().map(Some)),
            source => Either::Right(iter::once(range(source))),
        });
        let sources = sources.collect::<Option<Vec<_>>>()?;
        Some(iproduct!(protocols, sources).map(|(protocol, source)| Self { protocol, source }).collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Source {
    pub range: IpNet,
    pub interface: Option<String>,
}

// --- [PROTOCOLS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema, derive_more::Display)]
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
    pub fn covers(self, other: Self) -> bool { other.without([self]).is_empty() }

    fn meets(self, other: Self) -> bool { self.without([other]) != self.parts() }

    pub fn parts(self) -> Vec<Self> { if self == Self::Any { vec![Self::Tcp(Ports::ALL), Self::Udp(Ports::ALL), Self::Icmp] } else { vec![self] } }

    pub fn without(self, taken: impl IntoIterator<Item = Self>) -> Vec<Self> {
        let remainder = |part: Self, cut: Self| match (part, cut) {
            (Self::Tcp(ports), Self::Tcp(taken)) => ports.without(taken).map(Self::Tcp).collect(),
            (Self::Udp(ports), Self::Udp(taken)) => ports.without(taken).map(Self::Udp).collect(),
            (Self::Icmp, Self::Icmp) | (_, Self::Any) => Vec::new(),
            (part, Self::Tcp(_) | Self::Udp(_) | Self::Icmp) => vec![part],
        };
        taken.into_iter().fold(self.parts(), |left, cut| left.into_iter().flat_map(|part| remainder(part, cut)).collect())
    }

    pub const fn wire(self) -> (Option<&'static str>, Option<Ports>) {
        match self {
            Self::Tcp(ports) => (Some("tcp"), Some(ports)),
            Self::Udp(ports) => (Some("udp"), Some(ports)),
            Self::Icmp => (Some("icmp"), None),
            Self::Any => (None, None),
        }
    }

    pub fn read<'text>(name: &str, ports: impl IntoIterator<Item = &'text str>) -> Option<Vec<Self>> {
        let ports = ports.into_iter().flat_map(|ports| ports.split(',')).map(|ports| ports.trim().parse::<Ports>().ok());
        ports.pad_using(1, |_| Some(Ports::ALL)).map(|ports| Self::named(name, ports?)).collect::<Option<Vec<_>>>().map(|protocols| protocols.concat())
    }

    pub fn named(name: &str, ports: Ports) -> Option<Vec<Self>> {
        match (name.to_ascii_lowercase().as_str(), ports) {
            ("tcp" | "6", ports) => Some(vec![Self::Tcp(ports)]),
            ("udp" | "17", ports) => Some(vec![Self::Udp(ports)]),
            ("icmp" | "1" | "icmpv6" | "ipv6-icmp" | "58", Ports::ALL) => Some(vec![Self::Icmp]),
            ("*" | "all" | "-1", Ports::ALL) => Some(vec![Self::Any]),
            ("*" | "all", ports) => Some(vec![Self::Tcp(ports), Self::Udp(ports)]),
            _ => None,
        }
    }
}

// --- [PORTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String")]
pub struct Ports {
    first: u16,
    last: u16,
}

impl Ports {
    pub const ALL: Self = Self { first: 0, last: u16::MAX };

    pub const fn new(first: u16, last: u16) -> Option<Self> { if first <= last { Some(Self { first, last }) } else { None } }

    pub const fn first(self) -> u16 { self.first }

    pub const fn last(self) -> u16 { self.last }

    fn without(self, taken: Self) -> impl Iterator<Item = Self> {
        let below = taken.first.checked_sub(1).and_then(|last| Self::new(self.first, last.min(self.last)));
        let above = taken.last.checked_add(1).and_then(|first| Self::new(first.max(self.first), self.last));
        [below, above].into_iter().flatten()
    }
}

impl From<RangeFrom<u16>> for Ports {
    fn from(range: RangeFrom<u16>) -> Self { Self { first: range.start, ..Self::ALL } }
}

impl From<u16> for Ports {
    fn from(port: u16) -> Self { Self { first: port, last: port } }
}

impl From<NonZero<u16>> for Ports {
    fn from(port: NonZero<u16>) -> Self { port.get().into() }
}

impl FromStr for Ports {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let port = |value: &str| value.trim().parse().map_err(|_| "expected a port number");
        match text.split_once('-') {
            None if matches!(text, "all" | "*") => Ok(Self::ALL),
            None => port(text).map(Self::from),
            Some((first, last)) => Self::new(port(first)?, port(last)?).ok_or("the first port exceeds the last port"),
        }
    }
}

impl fmt::Display for Ports {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}", [self.first, self.last].iter().dedup().format("-")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn overlap(left: &IpNet, right: &IpNet) -> bool { left.contains(right) || right.contains(left) }

pub fn range(text: &str) -> Option<IpNet> { text.parse::<IpNet>().or_else(|_| text.parse::<IpAddr>().map(IpNet::from)).ok().map(|range| range.trunc()) }
