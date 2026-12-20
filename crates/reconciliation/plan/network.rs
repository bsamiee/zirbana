use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use zirbana_document::environment::Environment;
use zirbana_document::error::grouped;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::names::Name;

// --- [PRIVATE ROUTES] ------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivatePath {
    pub network: Name,
    pub source: IpNet,
    pub destination: IpNet,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<IpAddr>,
}

impl PrivatePath {
    #[must_use]
    pub fn address(&self, addresses: impl IntoIterator<Item = IpAddr>) -> Option<IpAddr> {
        let candidates = addresses.into_iter().filter(|address| Self::accepts(self.destination, *address));
        match self.observed {
            Some(observed) => candidates.into_iter().find(|address| *address == observed),
            None => candidates.unique().exactly_one().ok(),
        }
    }

    pub(super) fn available(&self, source: &Name, target: &Name, addresses: &BTreeMap<Name, BTreeSet<IpAddr>>) -> bool {
        addresses.get(source).is_none_or(|listed| listed.iter().any(|&address| Self::accepts(self.source, address)))
            && addresses.get(target).is_none_or(|listed| self.address(listed.iter().copied()).is_some())
    }

    #[must_use]
    pub fn accepts(subnet: IpNet, address: IpAddr) -> bool {
        subnet.contains(&address)
            && match (subnet, address) {
                (IpNet::V4(subnet), IpAddr::V4(address)) => address.is_private() && (subnet.prefix_len() >= 31 || (address != subnet.network() && address != subnet.broadcast())),
                (IpNet::V6(_), IpAddr::V6(address)) => address.is_unique_local(),
                _ => false,
            }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Routes(BTreeMap<Id<{ Kind::Machine }>, BTreeMap<Id<{ Kind::Machine }>, PrivatePath>>);

impl Routes {
    pub fn iter(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &Id<{ Kind::Machine }>, &PrivatePath)> {
        self.0.iter().flat_map(|(source, destinations)| destinations.iter().map(move |(destination, path)| (source, destination, path)))
    }

    pub(super) fn new(environment: &Environment, addresses: &BTreeMap<Name, BTreeSet<IpAddr>>) -> Self {
        let paths = environment.networks.iter().flat_map(|network| {
            let attached = network.subnets.iter().flat_map(|subnet| subnet.machines.iter().map(move |machine| (machine, subnet.cidr)));
            attached.clone().cartesian_product(attached).filter(|((source, from), (target, to))| source != target && from.addr().is_ipv4() == to.addr().is_ipv4()).filter_map(
                |((source, from), (target, destination))| {
                    let path = PrivatePath { network: network.name.clone(), source: from, destination, observed: None };
                    let observed = addresses.get(target.name()).and_then(|listed| path.address(listed.iter().copied()));
                    path.available(source.name(), target.name(), addresses).then(|| ((source, target), [PrivatePath { observed, ..path }]))
                },
            )
        });
        let candidates = grouped::<_, _, Vec<_>>(paths);
        Self(grouped(candidates.into_iter().filter_map(|((source, target), paths)| {
            let selected = paths.into_iter().min_by(|a, b| (a.observed.is_none(), &a.network, a.destination, a.source).cmp(&(b.observed.is_none(), &b.network, b.destination, b.source)))?;
            Some((source.clone(), [(target.clone(), selected)]))
        })))
    }

    pub(super) fn path(&self, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> Option<&PrivatePath> { self.0.get(source)?.get(destination) }

    pub(super) fn reachable(&self, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>, private: bool, addresses: &BTreeMap<Name, BTreeSet<IpAddr>>) -> bool {
        source == destination || private && self.path(source, destination).is_some_and(|path| path.available(source.name(), destination.name(), addresses))
    }

    pub(super) fn selected(mut self, pairs: &BTreeSet<(&Id<{ Kind::Machine }>, &Id<{ Kind::Machine }>)>) -> Self {
        self.0.retain(|source, destinations| {
            destinations.retain(|destination, _| pairs.contains(&(source, destination)));
            !destinations.is_empty()
        });
        self
    }
}
