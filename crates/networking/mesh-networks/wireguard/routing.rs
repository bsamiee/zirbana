use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana_reachability::networks::{Route, Topology};

use super::{Member, Network};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) type Routes = BTreeMap<String, BTreeMap<String, Route<String>>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub endpoint: Option<IpAddr>,
    pub carries: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn routes(members: &BTreeMap<String, Member>) -> Routes {
    let topology = Topology::new(members.values().map(|member| member.host.clone()));
    let reached = |from: &String| members.keys().filter(|to| *to != from).filter_map(|to| Some((to.clone(), topology.underlay(from, to)?))).collect();
    members.keys().map(|from| (from.clone(), reached(from))).collect()
}

impl Network {
    pub fn peers(&self, name: &str) -> BTreeMap<&str, Peer> {
        let others = self.members.keys().map(String::as_str).filter(|other| *other != name);
        let carried = others.map(|other| (self.relay(name, other).unwrap_or(other), other.to_owned())).into_grouping_map().collect::<BTreeSet<_>>();
        carried.into_iter().map(|(peer, carries)| (peer, Peer { endpoint: self.endpoint(name, peer), carries })).collect()
    }

    pub fn callers(&self, name: &str) -> BTreeSet<&str> { self.dialed().filter(|&(from, to)| to == name && self.endpoint(to, from).is_none()).map(|(from, _)| from).collect() }
    pub fn relayed(&self) -> impl Iterator<Item = (&str, [&str; 2])> { self.pairs().filter_map(move |[one, other]| Some((self.relay(one, other)?, [one, other]))) }

    pub(super) fn dialed(&self) -> impl Iterator<Item = (&str, &str)> {
        let reached = self.routes.iter().flat_map(|(from, reached)| reached.keys().map(move |to| (from.as_str(), to.as_str())));
        reached.filter(move |(from, to)| self.endpoint(from, to).is_some())
    }

    pub(super) fn unconnected(&self) -> impl Iterator<Item = [&str; 2]> { self.pairs().filter(move |&[one, other]| !self.is_direct(one, other) && self.relay(one, other).is_none()) }

    fn endpoint(&self, from: &str, to: &str) -> Option<IpAddr> { self.routes.get(from)?.get(to)?.to?.address }
    fn is_direct(&self, one: &str, other: &str) -> bool { [(one, other), (other, one)].iter().any(|(from, to)| self.routes.get(*from).is_some_and(|reached| reached.contains_key(*to))) }
    fn pairs(&self) -> impl Iterator<Item = [&str; 2]> { self.members.keys().map(String::as_str).array_combinations() }

    fn relay(&self, one: &str, other: &str) -> Option<&str> {
        let mut relays = self.members.iter().filter(|(name, member)| member.relays && ![one, other].contains(&name.as_str()) && !self.is_direct(one, other)).map(|(name, _)| name.as_str());
        relays.find(|relay| self.is_direct(one, relay) && self.is_direct(relay, other))
    }
}
