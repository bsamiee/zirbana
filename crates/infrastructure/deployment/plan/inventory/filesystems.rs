use core::mem::discriminant;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use zirbana::filesystem::Source;
use zirbana::reference::{Address, ComputeTarget};
use zirbana_costs::{Partial, quotas::QuotaDemand};
use zirbana_reachability::networks::{Attachment, Host, Interface, Network};

use super::{Finding, Findings};
use crate::DeploymentError;
use crate::errors::refused;
use crate::machines::filesystems::hosted::{self, Reviewed};
use crate::network::connectivity::Connectivity;
use crate::operator::Operator;
use crate::plan::Draft;
use crate::plan::notes::Note;
use crate::state::Snapshot;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Findings {
    pub(super) fn of_filesystem(address: Address, reviewed: Result<Reviewed, DeploymentError>) -> Self {
        let mut findings = Self::default();
        let Some(Reviewed { observed, estimate, limits, loses_backups, parts }) = findings.settle(address.clone(), reviewed) else { return findings };
        findings.extend([Self::read(parts), Self::offered(&address, estimate, limits)]);
        findings.extend(loses_backups.then(|| Note::RemainingBackups { filesystem: address.clone() }));
        findings.extend([(address, observed)]);
        findings
    }
}

impl Draft<'_> {
    pub(super) async fn mount_targets(&self, connectivity: &Connectivity<'_>) -> Findings {
        let plain = self.environment.shared_filesystems.iter().filter(|filesystem| matches!(filesystem.source, Source::GoogleFilestore(_) | Source::NfsExport { .. }));
        let plain = plain.map(|filesystem| (Address::from(&filesystem.id), connectivity.mounting(&filesystem.id).iter().map(Address::from).collect::<BTreeSet<_>>()));
        let plain = plain.filter(|(_, machines)| !machines.is_empty()).map(|(filesystem, machines)| Note::UnencryptedMount { filesystem, machines });
        let open = hosted::open_targets(connectivity, &self.inventory.hosted).into_iter().map(|(target, network)| Note::OpenMountTarget { target, network });
        let mut findings = plain.chain(open).collect::<Findings>();
        findings.extend(hosted::refusals(connectivity, &self.inventory.hosted));
        let offers = OptionFuture::from(self.priced().map(|at| hosted::target_offers(connectivity, &self.inventory.hosted, at))).await.unwrap_or_default();
        let offers = offers.into_iter().map(|(address, (estimate, limits))| Findings::offered(&address, Some(estimate), limits.filter(|limits| *limits != Partial::default())));
        let ordered = offers.collect::<Findings>();
        let orders = ordered.0.iter().filter_map(Finding::try_as_offer_ref).filter_map(|(address, offer)| Some((address.clone(), offer.limits.as_ref()?.items.as_slice())));
        let exceeded = QuotaDemand::of(orders).into_iter().map(|demand| (demand.units(|_| true), demand)).filter(|(needed, demand)| *needed > demand.remaining);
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
            let scope = filesystem.source.provider_scope()?;
            Some((Address::from(&filesystem.id), hosted::networks(filesystem, environment, state), discriminant(&scope.account)))
        });
        let supplied = supplied.collect_vec();
        let interface = |network: Network, range: IpNet| Interface::new(network, Attachment { range, address: None });
        let undeclared = |filesystem: &Address, machine: &Address| interface(Network { name: machine.to_string(), declared_by: filesystem.to_string(), .. }, Ipv4Net::default().into());
        let located = environment.machines.iter().filter_map(|machine| Some((Address::from(&machine.id), discriminant(&machine.capacity.provider_scope()?.account)))).collect::<BTreeMap<_, _>>();
        let beside = |supplier| located.iter().filter(move |(_, provider)| **provider == supplier).map(|(machine, _)| machine);
        let joined = hosts.values().flat_map(|host| &host.interfaces).map(|interface| &interface.network).filter(|network| !network.is_encrypted());
        let joined = joined.map(|network| (network.name.as_str(), network)).collect::<BTreeMap<_, _>>();
        let filesystems = supplied.iter().map(|(address, networks, supplier)| {
            let interfaces = match networks {
                Some(networks) => {
                    let subnets = networks.iter().flat_map(|network| network.subnets.iter().map(move |subnet| (network.id.name().as_ref(), subnet.cidr)));
                    subnets.filter_map(|(network, range)| Some(interface((*joined.get(network)?).clone(), range))).collect()
                }
                None => beside(*supplier).map(|machine| undeclared(address, machine)).collect(),
            };
            Host { id: address.clone(), interfaces, .. }
        });
        let machines = hosts.values().map(|host| {
            let near = supplied.iter().filter(|(_, networks, supplier)| networks.is_none() && located.get(&host.id) == Some(supplier));
            let near = near.map(|(filesystem, ..)| undeclared(filesystem, &host.id));
            Host { interfaces: host.interfaces.iter().cloned().chain(near).collect(), ..host.clone() }
        });
        machines.chain(filesystems).collect()
    }
}
