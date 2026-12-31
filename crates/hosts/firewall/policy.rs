use core::fmt::{self, Display};
use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::ops::BitOr;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana_reachability::rules::{IngressRule, Protocol, Source};

use crate::ruleset::{Family, Table};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub published: BTreeMap<SocketAddr, BTreeSet<Source>>,
    pub host: Option<HostPolicy>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostPolicy {
    pub ssh: BTreeSet<NonZero<u16>>,
    pub public: BTreeSet<NonZero<u16>>,
    pub admissions: BTreeSet<IngressRule>,
    pub forwarded: BTreeSet<Forwarding>,
}

impl Policy {
    pub const NONE: Self = Self { published: BTreeMap::new(), host: None };

    pub fn publishing(listening: impl IntoIterator<Item = SocketAddr>, openings: impl IntoIterator<Item = (SocketAddr, Source)>) -> Self {
        let closed = listening.into_iter().map(|socket| (socket, None));
        let sources = closed.chain(openings.into_iter().map(|(socket, source)| (socket, Some(source)))).into_group_map();
        Self { published: sources.into_iter().map(|(socket, sources)| (socket, sources.into_iter().flatten().collect())).collect(), host: None }
    }
}

impl BitOr for &Policy {
    type Output = Policy;

    fn bitor(self, other: Self) -> Policy {
        let sources = |address: &SocketAddr| [self, other].into_iter().filter_map(|policy| policy.published.get(address)).flatten().cloned().collect::<BTreeSet<_>>();
        let published = iter::chain(self.published.keys(), other.published.keys()).map(|address| (*address, sources(address))).collect();
        Policy { published, host: iter::chain(&self.host, &other.host).cloned().reduce(|one, next| &one | &next) }
    }
}

impl BitOr for &HostPolicy {
    type Output = HostPolicy;

    fn bitor(self, other: Self) -> HostPolicy {
        HostPolicy { ssh: &self.ssh | &other.ssh, public: &self.public | &other.public, admissions: &self.admissions | &other.admissions, forwarded: &self.forwarded | &other.forwarded }
    }
}

impl HostPolicy {
    pub(crate) fn admits(&self, caller: IpAddr, port: u16) -> bool {
        let login = IngressRule { protocol: Protocol::Tcp(port.into()), source: caller.into() };
        caller.is_loopback() || self.public.iter().any(|public| public.get() == port) || self.admissions.iter().any(|open| open.covers(&login))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Forwarding {
    pub source: IpNet,
    pub destination: IpNet,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MATCHES]

const fn family(address: IpAddr) -> &'static str {
    match address {
        IpAddr::V4(_) => "ip",
        IpAddr::V6(_) => "ip6",
    }
}

fn sender(range: &IpNet) -> impl Display { fmt::from_fn(move |out| write!(out, "{} saddr {range}", family(range.addr()))) }

fn over(protocol: Protocol) -> impl Display {
    fmt::from_fn(move |out| match protocol {
        Protocol::Tcp(ports) => write!(out, "tcp dport {ports} "),
        Protocol::Udp(ports) => write!(out, "udp dport {ports} "),
        Protocol::Icmp => out.write_str("meta l4proto { icmp, icmpv6 } "),
        Protocol::Any => Ok(()),
    })
}

fn original_port(port: u16) -> impl Display { fmt::from_fn(move |out| write!(out, "meta l4proto tcp ct original proto-dst {port}")) }

fn receiver(address: IpAddr, direction: &str) -> impl Display {
    fmt::from_fn(move |out| match address {
        IpAddr::V4(address) if address.is_unspecified() => out.write_str("meta nfproto ipv4"),
        IpAddr::V6(address) if address.is_unspecified() => out.write_str("meta nfproto ipv6"),
        address => write!(out, "{direction}{} daddr {address}", family(address)),
    })
}

fn local(address: &SocketAddr) -> String { format!("{} tcp dport {}", receiver(address.ip(), ""), address.port()) }

fn translated(address: &SocketAddr) -> String { format!("ct status dnat {} {}", receiver(address.ip(), "ct original "), original_port(address.port())) }

// --- [TABLES]

fn chain(name: &str, hook: impl Display, rules: impl IntoIterator<Item = String>) -> String {
    format!("chain {name} {{\n{hook}\nct state established,related accept\n{}\n}}", rules.into_iter().format("\n"))
}

pub(crate) fn table(name: &str, Policy { published, host }: &Policy) -> Table {
    const LOCAL: [&str; 4] =
        [r#"iifname "lo" accept"#, "meta l4proto { icmp, icmpv6 } accept", "meta nfproto ipv4 udp sport 67 udp dport 68 accept", "meta nfproto ipv6 udp sport 547 udp dport 546 accept"];
    let accepting = |destination: fn(&SocketAddr) -> String| {
        let callers = published.iter().flat_map(|(address, sources)| sources.iter().map(move |source| (address, source)));
        callers.filter(|(address, source)| source.range.addr().is_ipv4() == address.is_ipv4()).map(move |(address, Source { range, interface })| {
            let interface = interface.iter().format_with("", |name, write| write(&format_args!("iifname \"{name}\" ")));
            format!("{interface}{} {} accept", sender(range), destination(address))
        })
    };
    let closing = |destination: fn(&SocketAddr) -> String| published.keys().map(move |address| format!("{} drop", destination(address)));
    let hosts = || host.iter();
    let sessions = hosts().flat_map(|host| &host.ssh).map(|port| format!("tcp dport {port} tcp flags ack accept"));
    let public = hosts().flat_map(|host| &host.public).map(|port| format!("tcp dport {port} accept"));
    let admissions = hosts().flat_map(|host| &host.admissions).map(|IngressRule { protocol, source }| format!("{} {}accept", sender(source), over(*protocol)));
    let entrances = hosts().flat_map(|host| &host.public).map(|port| format!("ct status dnat {} accept", original_port(port.get())));
    let forwarded = hosts()
        .flat_map(|host| &host.forwarded)
        .map(|Forwarding { source, destination }| format!("ct status dnat {} ct original {} daddr {destination} accept", sender(source), family(destination.addr())));
    let (default, unasked) = host.as_ref().map_or(("accept", None), |_| ("drop", Some("ct status dnat drop".to_owned())));
    let input = LOCAL.map(str::to_owned).into_iter().chain(sessions).chain(public).chain(admissions).chain(accepting(local)).chain(closing(local));
    let forward = entrances.chain(accepting(translated)).chain(closing(translated)).chain(forwarded).chain(unasked);
    let input = chain("input", format_args!("type filter hook input priority filter; policy {default};"), input);
    let forward = chain("forward", "type filter hook forward priority filter - 1; policy accept;", forward);
    Table { family: Family::Inet, name: name.to_owned(), body: format!("{input}\n{forward}") }
}
