use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join3;
use ipnet::IpNet;
use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use serde_with::DefaultOnNull;
use zirbana_accounts::{Mutations, Observation, Operation, ProviderError};

use super::{Client, PROVIDER, Reference};
use crate::peers::{Peer, Routes};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECORDS]

#[serde_with::apply(Vec => #[serde_as(as = "DefaultOnNull")] #[serde(default)])]
#[serde_with::serde_as]
#[derive(Debug, Deserialize)]
struct Network {
    id: String,
    name: String,
    description: Option<String>,
    policies: Vec<String>,
    routers: Vec<String>,
    resources: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Router {
    id: String,
    peer: Option<String>,
    peer_groups: Option<BTreeSet<String>>,
    enabled: bool,
}

#[derive(Debug, Deserialize)]
struct Record {
    #[serde(default)]
    name: String,
    #[serde(alias = "network")]
    address: Option<String>,
    domains: Option<Vec<String>>,
    #[serde(flatten)]
    router: Router,
}

impl Record {
    fn range(&self) -> Option<IpNet> {
        let address = self.address.as_deref().filter(|_| self.domains.as_ref().is_none_or(Vec::is_empty))?;
        address.parse::<IpNet>().or_else(|_| address.parse::<IpAddr>().map(IpNet::from)).ok().map(|range| range.trunc())
    }

    fn name(peer: &str, range: IpNet) -> String { format!("{peer}-{range}") }
}

// --- [ROUTES]

#[derive(Debug)]
struct RouteSet {
    routers: Vec<Router>,
    records: Vec<Record>,
    network: Option<Network>,
}

impl RouteSet {
    fn is_enabled_for(&self, peer: &str, groups: &BTreeSet<String>) -> Option<bool> {
        let serving = self.routers.iter().filter(|router| router.peer.as_deref() == Some(peer) || router.peer_groups.iter().flatten().any(|group| groups.contains(group)));
        serving.map(|router| router.enabled).max()
    }

    fn is_exclusive_to(&self, peer: &str) -> bool { self.routers.iter().all(|router| router.peer.as_deref() == Some(peer) && router.peer_groups.as_ref().is_none_or(BTreeSet::is_empty)) }

    fn belongs_to(&self, peer: &str) -> bool {
        self.network.as_ref().is_some_and(|network| network.name == peer && network.description.as_deref() == Some(description(peer).as_str())) && self.is_exclusive_to(peer)
    }
}

#[derive(Debug, Default)]
pub struct Routing(Vec<RouteSet>);

impl Routing {
    fn routes(&self) -> impl Iterator<Item = (IpNet, &RouteSet, &Record)> { self.0.iter().flat_map(|set| set.records.iter().filter_map(move |record| Some((record.range()?, set, record)))) }

    pub(super) fn through(&self, peer: &str, groups: &BTreeSet<String>) -> Routes {
        let assigned = self.routes().filter_map(|(range, set, record)| Some((range, set.is_enabled_for(peer, groups)? && record.router.enabled))).into_grouping_map().max();
        let enabled = assigned.iter().filter(|(_, is_enabled)| **is_enabled).map(|(range, _)| *range).collect();
        Routes { advertised: assigned.into_keys().collect(), enabled }
    }

    pub(super) fn removable(&self, peer: &str) -> Result<Vec<&str>, ProviderError> {
        let is_own = |record: &Record| record.range().is_some_and(|range| record.name == Record::name(peer, range));
        let checked = self.0.iter().filter_map(|set| {
            let is_attached = set.belongs_to(peer) || set.routers.iter().any(|router| router.peer.as_deref() == Some(peer));
            let network = set.network.as_ref().filter(|_| is_attached)?;
            let is_removable = set.belongs_to(peer) && network.policies.is_empty() && set.records.iter().all(is_own);
            Some(is_removable.then_some(network.id.as_str()).ok_or_else(|| PROVIDER.refuse(&network.id, "move the peer's other routes, resources or policies before removing it")))
        });
        checked.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn description(peer: &str) -> String { format!("Routes for peer {peer}") }

impl Client {
    pub(super) async fn routing(&self) -> Result<Routing, ProviderError> {
        let networks = self.api.get::<Vec<Network>>(["networks"], &[]).await?;
        let (routers, resources, routes) =
            join3(self.api.get::<Vec<Router>>(["networks", "routers"], &[]), self.api.get::<Vec<Record>>(["networks", "resources"], &[]), self.api.get::<Vec<Record>>(["routes"], &[])).await;
        let mut routers = routers?.into_iter().map(|router| (router.id.clone(), router)).collect::<BTreeMap<_, _>>();
        let mut resources = resources?.into_iter().map(|record| (record.router.id.clone(), record)).collect::<BTreeMap<_, _>>();
        let networks = networks.into_iter().map(|network| RouteSet {
            routers: network.routers.iter().filter_map(|id| routers.remove(id)).collect(),
            records: network.resources.iter().filter_map(|id| resources.remove(id)).collect(),
            network: Some(network),
        });
        Ok(Routing(networks.chain(routes?.into_iter().map(|record| RouteSet { routers: vec![record.router.clone()], records: vec![record], network: None })).collect()))
    }

    pub(super) async fn change_routes(&self, observation: &Observation<Peer>, change: &BTreeMap<IpNet, bool>) -> Result<Operation, ProviderError> {
        let (peer, groups) = (observation.identity.id.as_str(), &observation.observed.groups);
        let routing = self.routing().await?;
        let current = routing.through(peer, groups);
        let desired = current.after(change).map_err(|reason| PROVIDER.refuse(peer, reason))?;
        let missing = &desired - &current.enabled;
        let (withdrawn, others): (Vec<_>, Vec<_>) =
            routing.routes().partition(|(range, set, record)| !desired.contains(range) && record.router.enabled && set.is_enabled_for(peer, groups) == Some(true));
        let shared = withdrawn.iter().find(|(_, set, _)| !set.is_exclusive_to(peer));
        shared.map_or(Ok(()), |(range, ..)| Err(PROVIDER.refuse(range, "other peers route it too, and would lose it. Change their network or route in NetBird")))?;
        let is_restorable = |set: &RouteSet| set.is_exclusive_to(peer) && (set.network.is_none() || set.routers.iter().any(|router| router.enabled));
        let restored = others.into_iter().filter(|(range, set, _)| missing.contains(range) && is_restorable(set));
        let restored = restored.map(|(range, set, record)| (range, (set, record))).collect::<BTreeMap<_, _>>();
        let added = missing.iter().filter(|range| !restored.contains_key(range)).collect::<Vec<_>>();
        let own = PROVIDER.unique(peer, routing.0.iter().filter(|set| !added.is_empty() && set.network.as_ref().is_some_and(|network| network.name == peer)))?;
        let is_usable = own.is_none_or(|set| set.belongs_to(peer) && set.routers.iter().all(|router| router.enabled) && (!set.routers.is_empty() || set.records.is_empty()));
        is_usable.ok_or_else(|| PROVIDER.refuse(peer, "its route network belongs to another owner, has a disabled router or holds resources that nobody routes yet"))?;
        let adding = async {
            let network = match own.and_then(|set| set.network.as_ref()) {
                Some(network) => network.id.clone(),
                None => self.api.write::<Reference>(Method::POST, ["networks"], &json!({ "name": peer, "description": description(peer) })).await?.id,
            };
            let router = json!({ "peer": peer, "metric": 9999, "masquerade": true, "enabled": true });
            let attached = own.is_none_or(|set| set.routers.is_empty()).then(|| self.api.submit(Method::POST, ["networks", &network, "routers"], Some(&router)));
            let resources = added.iter().map(async |&range| {
                let resource = json!({ "name": Record::name(peer, *range), "address": range, "enabled": true, "groups": [] });
                self.api.submit(Method::POST, ["networks", &network, "resources"], Some(&resource)).await
            });
            Mutations::new().then(attached).then_each(resources).await.map_err(|error| if own.is_some() { error } else { error.unconfirmed() })
        };
        let toggled = restored.into_values().chain(withdrawn.into_iter().map(|(_, set, record)| (set, record))).map(|(set, record)| self.toggle(set.network.as_ref(), record));
        Mutations::new().then((!added.is_empty()).then_some(adding)).then_each(toggled).await
    }

    async fn toggle(&self, network: Option<&Network>, record: &Record) -> Result<Operation, ProviderError> {
        let id = record.router.id.as_str();
        let path = network.map_or_else(|| vec!["routes", id], |network| vec!["networks", &network.id, "resources", id]);
        let stored = self.api.get::<Map<String, Value>>(path.iter().copied(), &[]).await?;
        let update = stored.into_iter().filter(|(field, _)| !matches!(field.as_str(), "domains" | "peer_groups")).map(|(field, value)| {
            let value = match (field.as_str(), value) {
                ("enabled", _) => (!record.router.enabled).into(),
                ("groups", Value::Array(groups)) => groups.into_iter().map(|group| group.get("id").cloned().unwrap_or(group)).collect(),
                (_, value) => value,
            };
            (field, value)
        });
        self.api.submit(Method::PUT, path, Some(&update.collect::<Map<_, _>>())).await
    }
}
