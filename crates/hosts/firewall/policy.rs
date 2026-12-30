use core::cmp::Ordering;
use core::fmt::{self, Display};
use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use core::ops::RangeInclusive;
use std::collections::BTreeSet;

use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use itertools::Itertools;
use serde::{Deserialize, Serialize};

use crate::ruleset::{Family, Table};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Policy {
    pub published: BTreeSet<Published>,
    pub host: Option<HostPolicy>,
}

// --- [PUBLISHED_PORTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Published {
    pub address: IpAddr,
    pub port: NonZero<u16>,
    pub sources: BTreeSet<Source>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Source {
    pub range: IpNet,
    pub interface: Option<String>,
}

impl Published {
    fn arrivals(&self) -> impl Iterator<Item = impl Display> { self.sources.iter().filter(|source| source.range.addr().is_ipv4() == self.address.is_ipv4()).map(Source::arrival) }

    fn local(&self) -> String { format!("{} tcp dport {}", self.destination(""), self.port) }

    fn translated(&self) -> String { format!("ct status dnat {} {}", self.destination("ct original "), original_port(self.port)) }

    fn destination(&self, direction: &str) -> impl Display {
        fmt::from_fn(move |out| match self.address {
            IpAddr::V4(address) if address.is_unspecified() => out.write_str("meta nfproto ipv4"),
            IpAddr::V6(address) if address.is_unspecified() => out.write_str("meta nfproto ipv6"),
            address => write!(out, "{direction}{} daddr {address}", family(address)),
        })
    }
}

impl Source {
    fn arrival(&self) -> impl Display {
        fmt::from_fn(|out| {
            self.interface.iter().try_for_each(|interface| write!(out, "iifname \"{interface}\" "))?;
            sender(&self.range).fmt(out)
        })
    }
}

// --- [HOSTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HostPolicy {
    pub ssh: NonZero<u16>,
    pub operators: BTreeSet<IpNet>,
    pub public: BTreeSet<NonZero<u16>>,
    pub admissions: BTreeSet<Admission>,
    pub forwarded: BTreeSet<Forwarding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Admission {
    pub source: IpNet,
    pub protocol: Protocol,
    pub ports: RangeInclusive<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Forwarding {
    pub source: IpNet,
    pub destination: IpNet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Protocol {
    Tcp,
    Udp,
}

impl Admission {
    const fn tcp(source: IpNet, port: NonZero<u16>) -> Self { Self { source, protocol: Protocol::Tcp, ports: port.get()..=port.get() } }

    const fn key(&self) -> (IpNet, Protocol, u16, u16) { (self.source, self.protocol, *self.ports.start(), *self.ports.end()) }

    fn rule(&self) -> String {
        let (source, protocol, first, last) = self.key();
        format!("{} {protocol} dport {} accept", sender(&source), [first, last].iter().dedup().format("-"))
    }
}

impl Ord for Admission {
    fn cmp(&self, other: &Self) -> Ordering { self.key().cmp(&other.key()) }
}

impl PartialOrd for Admission {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) }
}

impl Forwarding {
    fn rule(&self) -> String {
        let Self { source, destination } = self;
        format!("ct status dnat {} ct original {} daddr {destination} accept", sender(source), family(destination.addr()))
    }
}

impl HostPolicy {
    fn admissions(&self) -> impl Iterator<Item = Admission> {
        let everybody = [IpNet::V4(Ipv4Net::default()), IpNet::V6(Ipv6Net::default())];
        let operators = self.operators.iter().map(|&range| Admission::tcp(range, self.ssh));
        let public = self.public.iter().cartesian_product(everybody).map(|(&port, everybody)| Admission::tcp(everybody, port));
        operators.chain(public).chain(self.admissions.iter().cloned())
    }

    pub(crate) fn admits(&self, caller: IpAddr, port: u16) -> bool {
        caller.is_loopback() || self.admissions().any(|admission| admission.protocol == Protocol::Tcp && admission.ports.contains(&port) && admission.source.contains(&caller))
    }

    fn input(&self) -> impl Iterator<Item = String> {
        let sessions = format!("tcp dport {} tcp flags ack accept", self.ssh);
        iter::once(sessions).chain(self.admissions().map(|admission| admission.rule()))
    }

    fn entrances(&self) -> impl Iterator<Item = String> { self.public.iter().map(|&port| format!("ct status dnat {} accept", original_port(port))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn family(address: IpAddr) -> &'static str {
    match address {
        IpAddr::V4(_) => "ip",
        IpAddr::V6(_) => "ip6",
    }
}

fn sender(range: &IpNet) -> impl Display { fmt::from_fn(move |out| write!(out, "{} saddr {range}", family(range.addr()))) }

fn original_port(port: NonZero<u16>) -> impl Display { fmt::from_fn(move |out| write!(out, "meta l4proto tcp ct original proto-dst {port}")) }

fn chain(name: &str, hook: impl Display, groups: impl IntoIterator<Item = BTreeSet<String>>) -> String {
    let rules = iter::once("ct state established,related accept".to_owned()).chain(groups.into_iter().flatten());
    format!("chain {name} {{\n{hook}\n{}\n}}", rules.format("\n"))
}

pub(crate) fn table<'policy>(name: &str, policies: impl Iterator<Item = &'policy Policy> + Clone) -> Table {
    const LOCAL: [&str; 4] =
        [r#"iifname "lo" accept"#, "meta l4proto { icmp, icmpv6 } accept", "meta nfproto ipv4 udp sport 67 udp dport 68 accept", "meta nfproto ipv6 udp sport 547 udp dport 546 accept"];
    let hosts = policies.clone().filter_map(|policy| policy.host.as_ref());
    let published = policies.flat_map(|policy| &policy.published);
    let accepting = |destination: fn(&Published) -> String| published.clone().flat_map(move |port| port.arrivals().map(move |arrival| format!("{arrival} {} accept", destination(port))));
    let closing = |destination: fn(&Published) -> String| -> BTreeSet<String> { published.clone().map(|port| format!("{} drop", destination(port))).collect() };
    let (default, translated) = hosts.clone().next().map_or(("accept", None), |_| ("drop", Some("ct status dnat drop".to_owned())));
    let input = [LOCAL.map(str::to_owned).into(), hosts.clone().flat_map(HostPolicy::input).chain(accepting(Published::local)).collect(), closing(Published::local)];
    let forward = [
        hosts.clone().flat_map(HostPolicy::entrances).chain(accepting(Published::translated)).collect(),
        closing(Published::translated),
        hosts.flat_map(|host| &host.forwarded).map(Forwarding::rule).collect(),
        translated.into_iter().collect(),
    ];
    let input = chain("input", format_args!("type filter hook input priority filter; policy {default};"), input);
    let forward = chain("forward", "type filter hook forward priority filter - 1; policy accept;", forward);
    Table { family: Family::Inet, name: name.to_owned(), body: format!("{input}\n{forward}") }
}
