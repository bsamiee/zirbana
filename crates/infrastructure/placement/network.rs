use core::fmt;
use core::mem::discriminant;
use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::network::{Provider, Subnet, Vpc};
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivatePath {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<PathKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<Name>,
    pub destination: IpNet,
    pub source: IpNet,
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
    pub fn accepts_source(&self, address: IpAddr) -> bool { accepts(self.source, address) }

    #[must_use]
    pub fn address(&self, addresses: impl IntoIterator<Item = IpAddr>) -> Option<IpAddr> {
        addresses.into_iter().filter(|&address| accepts(self.destination, address)).min_by_key(|&address| (Some(address) != self.observed, address))
    }
}

struct End<'run> {
    machine: &'run Id<{ Kind::Machine }>,
    subnet: Option<(&'run Vpc, &'run Subnet)>,
    range: IpNet,
    address: Option<IpAddr>,
}

struct Attachments<'run> {
    evidence: &'run Evidence,
    ends: BTreeMap<&'run Id<{ Kind::Machine }>, Vec<End<'run>>>,
}

impl<'run> Attachments<'run> {
    fn new(document: &Document, environment: &'run Environment, evidence: &'run Evidence, provisional: bool) -> Self {
        let ends = environment.machines.iter().map(|Machine { id: machine, .. }| {
            let listed = evidence.addresses.get(machine.name());
            let pending = provisional && listed.is_none() && evidence.pending_network.contains(machine.name());
            let subnets = environment.subnets_for(machine).flat_map(|(network, subnet)| {
                let held = listed.into_iter().flatten().copied().filter(move |&address| accepts(subnet.cidr, address)).map(Some);
                held.chain(pending.then_some(None)).map(move |address| End { machine, subnet: Some((network, subnet)), range: subnet.cidr, address })
            });
            let overlay = evidence.overlay_addresses.get(machine.name()).filter(|_| document.network.is_some()).into_iter().flatten().copied().filter(|&address| private_address(address));
            (machine, subnets.chain(overlay.map(|address| End { machine, subnet: None, range: address.into(), address: Some(address) })).collect())
        });
        Self { evidence, ends: ends.collect() }
    }

    fn of(&self, machine: &Id<{ Kind::Machine }>) -> &[End<'run>] { self.ends.get(machine).map_or_default(Vec::as_slice) }

    fn forwards(&self, gateway: &Id<{ Kind::Machine }>, network: &Vpc, to: &End<'_>) -> bool {
        let is_attached = |end: &End<'_>| discriminant(&end.range) == discriminant(&to.range) && end.subnet.is_some_and(|(held, _)| held.id == network.id);
        self.evidence.machines.get(gateway.name()).is_some_and(|limits| limits.available) && self.of(gateway).iter().any(is_attached)
    }

    fn path(&self, from: &End<'_>, to: &End<'_>) -> Option<PrivatePath> {
        let destination = to.address.map_or(to.range, IpNet::from);
        let is_connected = |end: &End<'_>| end.range.contains(&destination);
        let path = |kind| PrivatePath { kind, network: from.subnet.map(|(network, _)| network.id.name().clone()), destination: to.range, source: from.range, observed: to.address };
        match (from.subnet, to.subnet) {
            _ if discriminant(&from.range) != discriminant(&to.range) => None,
            (None, None) => Some(path(Some(PathKind::Overlay))),
            (Some((network, _)), Some((remote, _))) if self.of(from.machine).iter().any(is_connected) => (is_connected(from) && network.id == remote.id).then(|| path(None)),
            (Some((network, near)), Some((remote, far))) => {
                let via = gateway(remote, near, far, destination).filter(|via| ![from.machine, to.machine].contains(via));
                let peering = (network.id != remote.id).then(|| PathKind::Peering { destination_network: remote.id.name().clone() });
                let is_joined = peering.is_none() || network.peers.contains(&remote.id) || remote.peers.contains(&network.id);
                let is_open = is_joined && via.is_none_or(|via| self.forwards(via, network, to));
                is_open.then(|| path(peering.or_else(|| via.map(|machine| PathKind::Gateway { machine: machine.clone() }))))
            }
            (Some(_), None) | (None, Some(_)) => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Routes(BTreeMap<Id<{ Kind::Machine }>, BTreeMap<Id<{ Kind::Machine }>, Vec<PrivatePath>>>);

impl Routes {
    pub fn iter(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &Id<{ Kind::Machine }>, &PrivatePath)> {
        self.0.iter().flat_map(|(source, destinations)| destinations.iter().flat_map(move |(destination, paths)| paths.iter().map(move |path| (source, destination, path))))
    }

    pub(super) fn new(document: &Document, environment: &Environment, evidence: &Evidence, provisional: bool) -> Self {
        let attachments = Attachments::new(document, environment, evidence, provisional);
        let pairs = attachments.ends.values().flatten().tuple_combinations().filter(|(one, other)| one.machine != other.machine);
        let opened = pairs.filter_map(|(one, other)| Some([(one, other, attachments.path(one, other)?), (other, one, attachments.path(other, one)?)]));
        let paths = grouped::<_, _, BTreeSet<_>>(opened.flatten().map(|(from, to, path)| ((from.machine, to.machine), [path])));
        Self(grouped(paths.into_iter().map(|((source, destination), paths)| (source.clone(), [(destination.clone(), paths.into_iter().collect())]))))
    }

    #[must_use]
    pub fn between(&self, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> &[PrivatePath] {
        self.0.get(source).and_then(|destinations| destinations.get(destination)).map_or_default(Vec::as_slice)
    }

    pub(super) fn reachable(&self, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> bool { !self.between(source, destination).is_empty() }

    pub(super) fn selected(mut self, pairs: &BTreeSet<(&Id<{ Kind::Machine }>, &Id<{ Kind::Machine }>)>) -> Self {
        self.0.retain(|source, destinations| {
            destinations.retain(|destination, _| pairs.contains(&(source, destination)));
            !destinations.is_empty()
        });
        self
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn private_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => address.is_private() || address.is_shared(),
        IpAddr::V6(address) => address.is_unique_local(),
    }
}

fn accepts(range: IpNet, address: IpAddr) -> bool { range.contains(&address) && private_address(address) }

fn gateway<'run>(network: &'run Vpc, near: &'run Subnet, far: &Subnet, destination: IpNet) -> Option<&'run Id<{ Kind::Machine }>> {
    let local = match &network.provider {
        Some(Provider::Google { .. }) => None,
        Some(Provider::Digitalocean { .. }) => Some(&far.cidr),
        None | Some(Provider::Aws { .. } | Provider::Azure { .. }) => network.blocks.iter().find(|block| block.contains(&far.cidr)),
    }?;
    let overriding = near.routes.iter().filter(|route| route.to.contains(&destination) && route.to.prefix_len() >= local.prefix_len());
    overriding.max_by_key(|route| route.to.prefix_len()).map(|route| &route.via)
}
