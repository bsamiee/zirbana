use core::mem::discriminant;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use jiff::Timestamp;
use zirbana::environment::Environment;
use zirbana::filesystem::{Server, Source};
use zirbana::reference::{Address, ComputeTarget};
use zirbana_accounts::{ProviderError, quotas::Quota};
use zirbana_compute::quotas::{Charge, charges};
use zirbana_placement::placement::Placement;
use zirbana_reachability::networks::{Attachment, Host, Interface, Network};
use zirbana_volumes::offers::Offer;

use super::Inventory;
use crate::DeploymentError;
use crate::errors::refused;
use crate::machines::filesystems::hosted::{self, Reviewed};
use crate::network::connectivity::Connectivity;
use crate::plan::Planner;
use crate::plan::notes::Note;
use crate::state::Snapshot;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(planner: &Planner<'_>, state: &Snapshot, selected: impl Fn(&Address) -> bool) -> Vec<(Address, Result<Reviewed, DeploymentError>)> {
    let Planner { operator, named, bound, review, .. } = planner;
    hosted::observe(named, &operator.accounts, state, *bound, selected, review.shows_prices().then(Timestamp::now)).await
}

impl Inventory {
    pub(super) fn supply(&mut self, read: Vec<(Address, Result<Reviewed, DeploymentError>)>) {
        for (address, reviewed) in read {
            let Some(Reviewed { observed, estimate, quotas, loses_backups, parts }) = self.settle(address.clone(), reviewed) else { continue };
            self.filesystems.extend(estimate.map(|estimate| (address.clone(), estimate)));
            self.limit(&address, quotas);
            self.notes.extend(loses_backups.then(|| Note::RemainingBackups { filesystem: address.clone() }));
            parts.into_iter().for_each(|(part, observation)| self.enter(part, observation));
            self.hosted.insert(address, observed);
        }
    }

    fn limit(&mut self, order: &Address, quotas: Option<Vec<Result<Quota, ProviderError>>>) {
        let Some(quotas) = quotas else { return };
        let (quotas, unread): (Vec<_>, Vec<_>) = quotas.into_iter().partition_result();
        self.notes.extend(unread.iter().map(|error| Note::UnreadQuota { order: order.clone(), reason: Report::new(error).to_string() }));
        self.quotas.insert(order.clone(), quotas);
    }

    pub(super) async fn review_targets(&mut self, planner: &Planner<'_>, placement: &Placement, state: Option<&Snapshot>) {
        let Some(state) = state else { return };
        let (notes, offers) = {
            let connectivity = Connectivity::new((planner.operator.document, planner.named, &planner.operator.project), (placement, state, self), |_| None);
            let priced = planner.review.shows_prices().then(async || hosted::target_offers(&connectivity, &self.hosted, Timestamp::now()).await);
            let plain = planner.named.shared_filesystems.iter().filter(|filesystem| matches!(filesystem.source, Source::GoogleFilestore(_) | Source::NfsExport { .. }));
            let plain = plain.map(|filesystem| (Address::from(&filesystem.id), connectivity.mounting(&filesystem.id).iter().map(Address::from).collect::<BTreeSet<_>>()));
            let plain = plain.filter(|(_, machines)| !machines.is_empty()).map(|(filesystem, machines)| Note::UnencryptedMount { filesystem, machines });
            let open = hosted::open_targets(&connectivity, &self.hosted).into_iter().map(|(target, network)| Note::OpenMountTarget { target, network });
            (plain.chain(open).collect_vec(), OptionFuture::from(priced).await.unwrap_or_default())
        };
        self.notes.extend(notes);
        let ordered = offers.iter().map(|(address, _)| address.clone()).collect::<BTreeSet<_>>();
        for (address, Offer { estimate, quotas }) in offers {
            self.limit(&address, Some(quotas).filter(|quotas| !quotas.is_empty()));
            self.filesystems.insert(address, estimate);
        }
        let orders = self.quotas.iter().filter(|(address, _)| ordered.contains(address)).map(|(address, quotas)| (address.clone(), quotas.as_slice(), <&[_]>::default()));
        let exceeded = charges(orders).into_iter().filter(|charge| charge.required.values().sum::<u64>() > charge.remaining);
        let refusals = exceeded.flat_map(|Charge { scope, name, remaining, required, .. }| {
            let needed = required.values().sum::<u64>();
            let reason = format!("{name} ({scope}) has {remaining} left, and this plan needs {needed}");
            required.into_keys().map(move |order| refused(&order, reason.clone()))
        });
        let refusals = refusals.collect_vec();
        self.fail(refusals);
    }

    pub(super) fn with_filesystems(environment: &Environment, hosts: &BTreeMap<ComputeTarget, Host<Address>>, state: Option<&Snapshot>) -> Vec<Host<Address>> {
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
