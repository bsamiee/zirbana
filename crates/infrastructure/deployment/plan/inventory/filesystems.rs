use core::mem::discriminant;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use zirbana::filesystem::{Server, Source};
use zirbana::reference::{Address, ComputeTarget};
use zirbana_compute::quotas::{QuotaDemand, demands};
use zirbana_reachability::networks::{Attachment, Host, Interface, Network};

use super::Findings;
use crate::DeploymentError;
use crate::errors::refused;
use crate::machines::filesystems::hosted::{self, Observed, Reviewed};
use crate::network::connectivity::Connectivity;
use crate::operator::Operator;
use crate::plan::Draft;
use crate::plan::notes::Note;
use crate::state::Snapshot;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Findings {
    pub(super) fn of_filesystem(address: Address, reviewed: Result<Reviewed, DeploymentError>) -> (Option<(Address, Observed)>, Self) {
        let mut findings = Self::default();
        let Some(Reviewed { observed, estimate, quotas, loses_backups, parts }) = findings.settle(address.clone(), reviewed) else { return (None, findings) };
        findings.extend([Self::read(parts), Self::offered(&address, estimate, quotas)]);
        findings.extend(loses_backups.then(|| Note::RemainingBackups { filesystem: address.clone() }));
        (Some((address, observed)), findings)
    }
}

impl Draft<'_> {
    pub(super) async fn mount_targets(&self, connectivity: &Connectivity<'_>) -> Findings {
        let plain = self.environment.shared_filesystems.iter().filter(|filesystem| matches!(filesystem.source, Source::GoogleFilestore(_) | Source::NfsExport { .. }));
        let plain = plain.map(|filesystem| (Address::from(&filesystem.id), connectivity.mounting(&filesystem.id).iter().map(Address::from).collect::<BTreeSet<_>>()));
        let plain = plain.filter(|(_, machines)| !machines.is_empty()).map(|(filesystem, machines)| Note::UnencryptedMount { filesystem, machines });
        let open = hosted::open_targets(connectivity, &self.inventory.hosted).into_iter().map(|(target, network)| Note::OpenMountTarget { target, network });
        let mut findings = plain.chain(open).collect::<Findings>();
        let offers = OptionFuture::from(self.priced().map(|at| hosted::target_offers(connectivity, &self.inventory.hosted, at))).await.unwrap_or_default();
        let offers = offers.into_iter().map(|(address, offer)| Findings::offered(&address, Some(offer.estimate), Some(offer.quotas).filter(|quotas| !quotas.is_empty())));
        let ordered = offers.collect::<Findings>();
        let orders = ordered.offers.iter().filter_map(|(address, offer)| Some((address.clone(), offer.quotas.as_deref()?, <&[_]>::default())));
        let exceeded = demands(orders).into_iter().map(|demand| (demand.units(|_| true), demand)).filter(|(needed, demand)| *needed > demand.remaining);
        findings.extend(exceeded.flat_map(|(needed, QuotaDemand { scope, name, remaining, required, .. })| {
            let reason = format!("{name} ({scope}) has {remaining} left, and this plan needs {needed}");
            required.into_keys().map(move |order| refused(&order, reason.clone()))
        }));
        findings.extend([ordered]);
        findings
    }
}

impl Operator<'_> {
    pub(super) fn with_filesystems(&self, hosts: &BTreeMap<ComputeTarget, Host<Address>>, state: Option<&Snapshot>) -> Vec<Host<Address>> {
        let environment = self.environment;
        let supplied = environment.shared_filesystems.iter().filter_map(|filesystem| {
            let Server::Supplier(scope) = environment.filesystem_server(&filesystem.id)? else { return None };
            Some((Address::from(&filesystem.id), hosted::networks(filesystem, environment, state), discriminant(&scope.location)))
        });
        let supplied = supplied.collect_vec();
        let interface =
            |network: Network, range: IpNet| Interface { device: None, network, attachment: Attachment { range, address: None }, masquerade: None, routes: BTreeMap::new(), forwards: false };
        let undeclared = |filesystem: &Address, machine: &Address| {
            let network = Network { name: machine.to_string(), declared_by: filesystem.to_string(), identity: None, prefixes: BTreeSet::new(), peers: BTreeMap::new() };
            interface(network, Ipv4Net::default().into())
        };
        let located = environment.machines.iter().filter_map(|machine| Some((Address::from(&machine.id), discriminant(&machine.capacity.provider_scope()?.location)))).collect::<BTreeMap<_, _>>();
        let beside = |location| located.iter().filter(move |(_, provider)| **provider == location).map(|(machine, _)| machine);
        let joined = hosts.values().flat_map(|host| &host.interfaces).map(|interface| &interface.network).filter(|network| !network.is_encrypted());
        let joined = joined.map(|network| (network.name.as_str(), network)).collect::<BTreeMap<_, _>>();
        let filesystems = supplied.iter().map(|(address, networks, location)| {
            let interfaces = match networks {
                Some(networks) => {
                    let subnets = networks.iter().flat_map(|network| network.subnets.iter().map(move |subnet| (network.id.name().as_ref(), subnet.cidr)));
                    subnets.filter_map(|(network, range)| Some(interface((*joined.get(network)?).clone(), range))).collect()
                }
                None => beside(*location).map(|machine| undeclared(address, machine)).collect(),
            };
            Host { id: address.clone(), addresses: BTreeSet::new(), egress: None, interfaces }
        });
        let machines = hosts.values().map(|host| {
            let near = supplied.iter().filter(|(_, networks, location)| networks.is_none() && located.get(&host.id) == Some(location));
            let near = near.map(|(filesystem, ..)| undeclared(filesystem, &host.id));
            Host { interfaces: host.interfaces.iter().cloned().chain(near).collect(), ..host.clone() }
        });
        machines.chain(filesystems).collect()
    }
}
