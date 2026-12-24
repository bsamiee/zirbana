use core::fmt;
use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};

use crate::scheduling::Evidence;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum PathKind {
    #[display("peered with {destination_network}")]
    Peering { destination_network: Name },
    #[display("through {machine}")]
    Gateway { machine: Id<{ Kind::Machine }> },
    #[display("via overlay")]
    Overlay,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivatePath {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<Name>,
    pub source: IpNet,
    pub destination: IpNet,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<PathKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<IpAddr>,
}

impl fmt::Display for PrivatePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} to {}", self.source, self.destination)?;
        self.network.iter().try_for_each(|network| write!(f, " via {network}"))?;
        self.kind.iter().try_for_each(|kind| write!(f, " {kind}"))?;
        self.observed.iter().try_for_each(|address| write!(f, " at {address}"))
    }
}

impl PrivatePath {
    #[must_use]
    pub fn accepts_source(&self, address: IpAddr) -> bool { self.accepts_address(self.source, address) }

    #[must_use]
    pub fn address(&self, addresses: impl IntoIterator<Item = IpAddr>) -> Option<IpAddr> {
        let accepted = addresses.into_iter().filter(|&address| self.accepts_address(self.destination, address)).collect::<BTreeSet<_>>();
        self.observed.filter(|observed| accepted.contains(observed)).or_else(|| accepted.into_iter().exactly_one().ok())
    }

    fn accepts_address(&self, subnet: IpNet, address: IpAddr) -> bool {
        match &self.kind {
            Some(PathKind::Overlay) => subnet.contains(&address) && overlay_address(address),
            None | Some(PathKind::Peering { .. } | PathKind::Gateway { .. }) => Self::accepts(subnet, address),
        }
    }

    fn accepts(subnet: IpNet, address: IpAddr) -> bool {
        match (subnet, address) {
            (IpNet::V4(subnet), IpAddr::V4(address)) =>
                subnet.contains(&address) && private_address(address.into()) && (subnet.prefix_len() >= 31 || (address != subnet.network() && address != subnet.broadcast())),
            (IpNet::V6(subnet), IpAddr::V6(address)) => subnet.contains(&address) && address.is_unique_local(),
            _ => false,
        }
    }

    fn available(&self, source: &Name, target: &Name, evidence: &Evidence, deferred: bool) -> bool {
        let overlay = matches!(self.kind, Some(PathKind::Overlay));
        let addresses = if overlay { &evidence.overlay_addresses } else { &evidence.addresses };
        let observed = |name| addresses.get(name);
        let pending = |name| deferred && !overlay && evidence.pending_network.contains(name);
        let gateway = match &self.kind {
            Some(PathKind::Gateway { machine }) =>
                evidence.machines.get(machine.name()).is_some_and(|limits| limits.available)
                    && evidence.addresses.get(machine.name()).is_none_or(|listed| listed.iter().any(|&ip| private_address(ip) && ip.is_ipv4() == self.source.addr().is_ipv4())),
            _ => true,
        };
        gateway
            && observed(source).map_or_else(|| pending(source), |listed| listed.iter().any(|&ip| self.accepts_source(ip)))
            && observed(target).map_or_else(|| pending(target), |listed| self.address(listed.iter().copied()).is_some())
    }

    fn pairs_with(&self, reverse: &Self) -> bool {
        let same_domain = match (&self.network, &self.kind, &reverse.network, &reverse.kind) {
            (origin, Some(PathKind::Overlay), remote, Some(PathKind::Overlay)) => origin == remote,
            (Some(origin), Some(PathKind::Peering { destination_network }), Some(remote), Some(PathKind::Peering { destination_network: back })) => origin == back && remote == destination_network,
            (Some(origin), None | Some(PathKind::Gateway { .. }), Some(remote), None | Some(PathKind::Gateway { .. })) => origin == remote,
            _ => false,
        };
        same_domain && reverse.source.contains(&self.destination) && reverse.destination.contains(&self.source)
    }
}

const fn overlay_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => address.is_shared(),
        IpAddr::V6(address) => address.is_unique_local(),
    }
}

#[must_use]
pub const fn private_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => address.is_private() || address.is_shared(),
        IpAddr::V6(address) => address.is_unique_local(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Routes(BTreeMap<Id<{ Kind::Machine }>, BTreeMap<Id<{ Kind::Machine }>, Vec<PrivatePath>>>);

impl Routes {
    pub fn iter(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &Id<{ Kind::Machine }>, &PrivatePath)> {
        self.0.iter().flat_map(|(source, destinations)| destinations.iter().flat_map(move |(destination, paths)| paths.iter().map(move |path| (source, destination, path))))
    }

    pub(super) fn new(document: &Document, environment: &Environment, evidence: &Evidence) -> Self {
        let networks = environment.networks.iter().map(|network| (&network.id, network)).collect::<BTreeMap<_, _>>();
        let overlays =
            document.network.iter().flat_map(|_| {
                let peers = environment
                    .machines
                    .iter()
                    .flat_map(|machine| evidence.overlay_addresses.get(machine.id.name()).into_iter().flatten().copied().filter(|&ip| overlay_address(ip)).map(|ip| (&machine.id, ip)));
                peers.clone().cartesian_product(peers).filter(|((source, from), (target, to))| source != target && from != to && from.is_ipv4() == to.is_ipv4()).map(
                    |((source, from), (target, to))| (source, target, PrivatePath { network: None, source: from.into(), destination: to.into(), kind: Some(PathKind::Overlay), observed: Some(to) }),
                )
            });
        let paths = environment.networks.iter().flat_map(|network| {
            let peers = network.peers.iter().filter_map(|name| networks.get(name).copied());
            let connections = peers.flat_map(move |peer| [(network, peer), (peer, network)]);
            core::iter::once((network, network)).chain(connections).flat_map(move |(left, right)| {
                attached(left).cartesian_product(attached(right)).filter_map(move |((source, origin), (target, subnet))| {
                    let observed = evidence.addresses.get(target.name()).and_then(|addresses| addresses.iter().copied().filter(|&ip| PrivatePath::accepts(subnet.cidr, ip)).exactly_one().ok());
                    let destination = observed.map_or(subnet.cidr, IpNet::from);
                    let kind = match (left.id == right.id, origin.cidr.contains(&destination)) {
                        (false, _) => Some(PathKind::Peering { destination_network: right.id.name().clone() }),
                        (true, true) => None,
                        (true, false) => origin
                            .routes
                            .iter()
                            .filter(|route| route.to.contains(&destination) && left.blocks.iter().any(|block| block.contains(&route.to) && block.prefix_len() < route.to.prefix_len()))
                            .max_by_key(|route| route.to.prefix_len())
                            .map(|route| PathKind::Gateway { machine: route.via.clone() }),
                    };
                    let path = PrivatePath { network: Some(left.id.name().clone()), source: origin.cidr, destination: subnet.cidr, kind, observed };
                    (source != target && origin.cidr.addr().is_ipv4() == subnet.cidr.addr().is_ipv4()).then_some((source, target, path))
                })
            })
        });
        let paths = paths.chain(overlays).filter(|(source, destination, path)| path.available(source.name(), destination.name(), evidence, true));
        let preferred = paths.sorted_unstable_by(|(_, _, left), (_, _, right)| {
            (left.observed.is_none(), &left.kind, &left.network, left.destination, left.source).cmp(&(right.observed.is_none(), &right.kind, &right.network, right.destination, right.source))
        });
        let destinations = grouped::<_, _, Vec<_>>(preferred.map(|(source, destination, path)| (source, [(destination, [path])])));
        let alternatives = destinations.into_iter().map(|(source, reached)| {
            let reached = grouped::<_, _, Vec<_>>(reached).into_iter().map(|(destination, candidates)| (destination.clone(), candidates.into_iter().dedup().collect()));
            (source.clone(), reached.collect())
        });
        Self(alternatives.collect())
    }

    #[must_use]
    pub fn between(&self, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> &[PrivatePath] {
        self.0.get(source).and_then(|destinations| destinations.get(destination)).map_or_default(Vec::as_slice)
    }

    pub(super) fn reachable(&self, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>, private: bool, evidence: &Evidence, deferred: bool) -> bool {
        source == destination
            || private
                && self.between(source, destination).iter().any(|path| {
                    path.available(source.name(), destination.name(), evidence, deferred)
                        && self.between(destination, source).iter().any(|reverse| path.pairs_with(reverse) && reverse.available(destination.name(), source.name(), evidence, deferred))
                })
    }

    pub(super) fn selected(mut self, pairs: &BTreeSet<(&Id<{ Kind::Machine }>, &Id<{ Kind::Machine }>)>) -> Self {
        self.0.retain(|source, destinations| {
            destinations.retain(|destination, _| pairs.contains(&(source, destination)));
            !destinations.is_empty()
        });
        self
    }
}

fn attached(network: &Vpc) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &zirbana::network::Subnet)> + Clone {
    network.subnets.iter().flat_map(|subnet| subnet.machines.iter().map(move |machine| (machine, subnet)))
}
