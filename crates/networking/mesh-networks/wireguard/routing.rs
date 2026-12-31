use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use zirbana_reachability::networks::{Attachment, Carrier, Reach, Route, Topology};

use super::Member;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PEERS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub endpoint: Option<IpAddr>,
    pub carries: BTreeSet<String>,
}

// --- [ROUTING]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Routing {
    routes: BTreeMap<String, BTreeMap<String, Route<String>>>,
    relays: BTreeSet<String>,
}

impl Routing {
    pub(super) fn new(members: &BTreeMap<String, Member>) -> Self {
        let topology = Topology::new(members.values().map(|member| member.host.clone()));
        let private = |from: &String, to: &String| topology.between(from, to).filter(|route| route.reach() != Reach::Mesh).min_by_key(|route| route.to.is_none_or(|to| to.address.is_none()));
        let public = |egress: Option<&BTreeSet<IpNet>>, address: IpAddr| {
            let from = egress.map(|ranges| ranges.iter().filter(|range| range.addr().is_ipv4() == address.is_ipv4()).copied().collect::<BTreeSet<_>>()).filter(|ranges| !ranges.is_empty());
            (from.is_some() == egress.is_some()).then(|| Route { to: Some(Attachment { range: address.into(), address: Some(address) }), from, ..Route::new(Carrier::Internet) })
        };
        let routes = members.iter().map(|(from, Member { host, .. })| {
            let others = members.iter().filter(|(to, _)| *to != from);
            let reached = others.filter_map(|(to, member)| {
                let route = private(from, to).or_else(|| member.public.iter().find_map(|&address| public(host.egress.as_ref(), address)));
                Some((to.clone(), route?))
            });
            (from.clone(), reached.collect())
        });
        Self { routes: routes.collect(), relays: members.iter().filter(|(_, member)| member.relays).map(|(name, _)| name.clone()).collect() }
    }

    fn route(&self, from: &str, to: &str) -> Option<&Route<String>> { self.routes.get(from)?.get(to) }

    fn is_direct(&self, one: &str, other: &str) -> bool { self.route(one, other).or_else(|| self.route(other, one)).is_some() }

    fn relay(&self, one: &str, other: &str) -> Option<&str> {
        let mut relays = self.relays.iter().map(String::as_str).filter(|relay| ![one, other].contains(relay) && !self.is_direct(one, other));
        relays.find(|relay| self.is_direct(one, relay) && self.is_direct(relay, other))
    }

    fn pairs(&self) -> impl Iterator<Item = [&str; 2]> { self.routes.keys().map(String::as_str).array_combinations() }

    pub(super) fn peers(&self, member: &str) -> BTreeMap<&str, Peer> {
        let others = self.routes.keys().map(String::as_str).filter(|other| *other != member);
        let carried = others.map(|other| (self.relay(member, other).unwrap_or(other), other.to_owned())).into_grouping_map().collect::<BTreeSet<_>>();
        carried.into_iter().map(|(peer, carries)| (peer, Peer { endpoint: self.route(member, peer).and_then(|route| route.to?.address), carries })).collect()
    }

    pub(super) fn dialed(&self) -> impl Iterator<Item = (&str, &str)> {
        let reached = self.routes.iter().flat_map(|(from, reached)| reached.iter().map(move |(to, route)| (from.as_str(), to.as_str(), route)));
        reached.filter(|(.., route)| route.to.is_some_and(|to| to.address.is_some())).map(|(from, to, _)| (from, to))
    }

    pub(super) fn callers(&self, member: &str) -> BTreeSet<IpNet> { self.routes.values().filter_map(|reached| reached.get(member)?.from.as_ref()).flatten().copied().collect() }

    pub(super) fn unidentified(&self) -> impl Iterator<Item = &str> {
        let callers = self.routes.iter().filter(|(_, reached)| reached.values().any(|route| route.from.is_none()));
        callers.map(|(member, _)| member.as_str())
    }

    pub(super) fn relayed(&self) -> impl Iterator<Item = (&str, [&str; 2])> { self.pairs().filter_map(move |[one, other]| Some((self.relay(one, other)?, [one, other]))) }

    pub(super) fn unconnected(&self) -> impl Iterator<Item = [&str; 2]> { self.pairs().filter(move |&[one, other]| !self.is_direct(one, other) && self.relay(one, other).is_none()) }
}
