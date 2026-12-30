use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use zirbana_reachability::networks::{Attachment, Host, Link, Topology};

use super::Member;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PEERS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub endpoint: Option<Attachment>,
    pub carries: BTreeSet<String>,
}

// --- [ENDPOINTS]

#[derive(Debug, Clone, PartialEq, Eq)]
struct Endpoint {
    address: Attachment,
    sources: BTreeSet<IpNet>,
}

impl Endpoint {
    fn private(links: impl Iterator<Item = Link<String>>) -> Option<Self> {
        let Link { to, from, .. } = links.filter(|link| !link.carrier.is_encrypted()).min_by_key(|link| link.to.address.is_none())?;
        Some(Self { address: to, sources: [from.extent()].into() })
    }

    fn public(from: &Host<String>, to: &Member) -> Option<Self> {
        let reached = to.public.iter().filter_map(|&address| {
            let sources = from.egress.iter().flatten().filter(|source| source.addr().is_ipv4() == address.range.addr().is_ipv4()).copied().collect::<BTreeSet<_>>();
            (from.egress.is_none() || !sources.is_empty()).then_some(Self { address, sources })
        });
        reached.min_by_key(|endpoint| endpoint.address.address.is_none())
    }
}

// --- [ROUTING]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Routing {
    endpoints: BTreeMap<String, BTreeMap<String, Endpoint>>,
    relays: BTreeSet<String>,
}

impl Routing {
    pub(super) fn new(members: &BTreeMap<String, Member>) -> Self {
        let topology = Topology::new(members.values().map(|member| member.host.clone()));
        let endpoints = members.iter().map(|(from, caller)| {
            let others = members.iter().filter(|(to, _)| *to != from);
            let reached = others.filter_map(|(to, member)| Some((to.clone(), Endpoint::private(topology.between(from, to)).or_else(|| Endpoint::public(&caller.host, member))?)));
            (from.clone(), reached.collect())
        });
        Self { endpoints: endpoints.collect(), relays: members.iter().filter(|(_, member)| member.relays).map(|(name, _)| name.clone()).collect() }
    }

    fn endpoint(&self, from: &str, to: &str) -> Option<&Endpoint> { self.endpoints.get(from)?.get(to) }

    fn is_direct(&self, one: &str, other: &str) -> bool { self.endpoint(one, other).or_else(|| self.endpoint(other, one)).is_some() }

    fn relay(&self, one: &str, other: &str) -> Option<&str> {
        let mut relays = self.relays.iter().map(String::as_str).filter(|relay| ![one, other].contains(relay) && !self.is_direct(one, other));
        relays.find(|relay| self.is_direct(one, relay) && self.is_direct(relay, other))
    }

    fn pairs(&self) -> impl Iterator<Item = [&str; 2]> { self.endpoints.keys().map(String::as_str).array_combinations() }

    pub(super) fn peers(&self, member: &str) -> BTreeMap<&str, Peer> {
        let others = self.endpoints.keys().map(String::as_str).filter(|other| *other != member);
        let carried = others.map(|other| (self.relay(member, other).unwrap_or(other), other.to_owned())).into_grouping_map().collect::<BTreeSet<_>>();
        carried.into_iter().map(|(peer, carries)| (peer, Peer { endpoint: self.endpoint(member, peer).map(|endpoint| endpoint.address), carries })).collect()
    }

    pub(super) fn dialed(&self) -> impl Iterator<Item = (&str, &str)> {
        let reached = self.endpoints.iter().flat_map(|(from, reached)| reached.iter().map(move |(to, endpoint)| (from.as_str(), to.as_str(), endpoint)));
        reached.filter(|(.., endpoint)| endpoint.address.address.is_some()).map(|(from, to, _)| (from, to))
    }

    pub(super) fn callers(&self, member: &str) -> BTreeSet<IpNet> { self.endpoints.values().filter_map(|reached| reached.get(member)).flat_map(|endpoint| &endpoint.sources).copied().collect() }

    pub(super) fn unidentified(&self) -> impl Iterator<Item = &str> {
        let callers = self.endpoints.iter().filter(|(_, reached)| reached.values().any(|endpoint| endpoint.sources.is_empty()));
        callers.map(|(member, _)| member.as_str())
    }

    pub(super) fn relayed(&self) -> impl Iterator<Item = (&str, [&str; 2])> { self.pairs().filter_map(move |[one, other]| Some((self.relay(one, other)?, [one, other]))) }

    pub(super) fn unconnected(&self) -> impl Iterator<Item = [&str; 2]> { self.pairs().filter(move |&[one, other]| !self.is_direct(one, other) && self.relay(one, other).is_none()) }
}
