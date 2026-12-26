use core::{net::IpAddr, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, TryStreamExt, future::join, stream};
use ipnet::IpNet;
use jiff::Timestamp;
use reqwest::{Method, StatusCode, Url};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::{CONCURRENT_READS, Discovery, Lookup, Observation, Operation, Provider, ProviderError, Resource, Scope, Supplier, http};

use crate::peers::{EnrollmentKey, EnrollmentKeySpec, IssuedKey, Peer, Peers, Routes};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ROUTES]

#[derive(Clone, Deserialize)]
struct Router {
    id: String,
    peer: Option<String>,
    peer_groups: Option<BTreeSet<String>>,
    enabled: bool,
}

impl Router {
    fn is_peer(&self, peer: &str) -> bool { self.peer.as_deref() == Some(peer) }

    fn is_exclusive_to(&self, peer: &str) -> bool { self.is_peer(peer) && self.peer_groups.as_ref().is_none_or(BTreeSet::is_empty) }
}

#[derive(Deserialize)]
struct Network<Routers = Arc<[Router]>> {
    id: String,
    name: String,
    description: Option<String>,
    policies: Option<Vec<String>>,
    routers: Routers,
}

impl Network {
    fn description(peer: &str) -> String { format!("Routes for peer {peer}") }

    fn belongs_to(&self, peer: &str) -> bool {
        self.name == peer && self.description.as_deref() == Some(Self::description(peer).as_str()) && self.routers.iter().all(|router| router.is_exclusive_to(peer))
    }
}

struct Route {
    path: Vec<String>,
    range: IpNet,
    enabled: bool,
    routers: Arc<[Router]>,
}

impl Route {
    fn is_enabled_for(&self, peer: &str, groups: &BTreeSet<String>) -> Option<bool> {
        let matching = self.routers.iter().filter(|router| router.is_peer(peer) || router.peer_groups.as_ref().is_some_and(|assigned| !assigned.is_disjoint(groups)));
        matching.map(|router| self.enabled && router.enabled).max()
    }

    fn is_exclusive_to(&self, peer: &str) -> bool { self.routers.iter().all(|router| router.is_exclusive_to(peer)) }

    fn range(address: &str) -> Option<IpNet> { address.parse::<IpNet>().or_else(|_| address.parse::<IpAddr>().map(IpNet::from)).ok().map(|range| range.trunc()) }

    fn name(peer: &str, range: IpNet) -> String { format!("{peer}-{range}") }

    fn for_peer(routes: &[Self], peer: &str, groups: &BTreeSet<String>) -> Routes {
        let assigned = routes.iter().filter_map(|route| Some((route.range, route.is_enabled_for(peer, groups)?.then_some(route.range))));
        let (advertised, enabled) = assigned.unzip::<_, _, _, Vec<_>>();
        Routes { advertised, enabled: enabled.into_iter().flatten().collect() }
    }
}

// --- [PEERS]

#[derive(Deserialize)]
struct Reference {
    id: String,
}

#[derive(Deserialize)]
struct LocalFlags {
    #[serde(default)]
    block_inbound: bool,
}

#[derive(Deserialize)]
struct PeerDetails {
    id: String,
    name: String,
    ip: IpAddr,
    ipv6: Option<IpAddr>,
    connected: bool,
    #[serde(default)]
    login_expired: bool,
    local_flags: Option<LocalFlags>,
    approval_required: bool,
    disapproval_reason: Option<String>,
    groups: Option<Vec<Reference>>,
}

impl PeerDetails {
    fn into_observation(self, routes: Option<&[Route]>) -> Observation<Peer> {
        let groups = self.groups.into_iter().flatten().map(|group| group.id).collect();
        let routes = routes.map(|routes| Route::for_peer(routes, &self.id, &groups));
        let peer = Peer { addresses: self.ipv6.into_iter().chain([self.ip]).collect(), groups, connected: Some(self.connected), approved: !self.approval_required, expires: None, routes };
        let failure = self
            .disapproval_reason
            .filter(|reason| !reason.is_empty())
            .or_else(|| self.login_expired.then(|| "peer login expired".to_owned()))
            .or_else(|| self.local_flags.is_some_and(|flags| flags.block_inbound).then(|| "peer blocks incoming connections".to_owned()));
        let ready = self.connected && peer.approved && failure.is_none();
        Observation { name: Some(self.name), failure, ..Observation::new(self.id.clone(), self.id, None, ready, peer) }
    }
}

// --- [MANAGEMENT_API]

#[derive(Debug, Clone)]
pub struct Client {
    api: http::Client,
    account: String,
}

impl Client {
    pub fn connect(endpoint: Url, token: &str) -> Result<Self, ProviderError> {
        let account = endpoint.as_str().trim_end_matches('/').to_owned();
        Ok(Self { api: http::Client::new(Provider::Netbird, http::client()?, endpoint)?.authorized("Token", token)?, account })
    }

    async fn networks(&self) -> Result<Vec<Network>, ProviderError> {
        let (networks, router_list) = join(self.api.get::<Vec<Network<Option<Vec<String>>>>>(["networks"], &[]), self.api.get::<Vec<Router>>(["networks", "routers"], &[])).await;
        let by_id = router_list?.into_iter().map(|router| (router.id.clone(), router)).collect::<BTreeMap<_, _>>();
        let resolved = networks?.into_iter().map(|Network { id, name, description, policies, routers }| {
            let routers = routers.into_iter().flatten().map(|router_id| by_id.get(&router_id).cloned()).collect::<Option<_>>().ok_or_else(|| ProviderError::incomplete(self.provider(), &id))?;
            Ok(Network { id, name, description, policies, routers })
        });
        resolved.collect()
    }

    async fn routes(&self, networks: &[Network]) -> Result<Vec<Route>, ProviderError> {
        let routed = networks.iter().filter(|network| !network.routers.is_empty()).map(Some);
        let reads = routed.chain([None]).map(|network| self.routes_in(network)).collect::<Vec<_>>();
        stream::iter(reads).buffered(CONCURRENT_READS).try_concat().await
    }

    async fn routes_in(&self, network: Option<&Network>) -> Result<Vec<Route>, ProviderError> {
        #[derive(Deserialize)]
        struct NetworkResource {
            #[serde(alias = "network")]
            address: Option<String>,
            domains: Option<Vec<String>>,
            #[serde(flatten)]
            router: Router,
        }
        let path = network.map_or_else(|| vec!["routes"], |network| vec!["networks", &network.id, "resources"]);
        let resources = self.api.get::<Vec<NetworkResource>>(path.iter().copied(), &[]).await?;
        let routes = resources.into_iter().filter_map(|NetworkResource { address, domains, router }| {
            let address = address.filter(|_| domains.as_ref().is_none_or(Vec::is_empty))?;
            let range = Route::range(&address)?;
            let path = path.iter().copied().chain([router.id.as_str()]).map(str::to_owned).collect();
            let enabled = router.enabled;
            let routers = network.map_or_else(|| Arc::from([Router { enabled: true, ..router }]), |network| Arc::clone(&network.routers));
            Some(Route { path, range, enabled, routers })
        });
        Ok(routes.collect())
    }

    async fn with_routes<T>(&self, peers: impl Future<Output = Result<T, ProviderError>>) -> Result<(T, Option<Vec<Route>>), ProviderError> {
        let (peers, routes) = join(peers, async { self.routes(&self.networks().await?).await }).await;
        let peers = peers?;
        match routes {
            Err(error) if matches!(error.status(), Some(StatusCode::FORBIDDEN | StatusCode::NOT_FOUND)) => Ok((peers, None)),
            routes => routes.map(|routes| (peers, Some(routes))),
        }
    }

    async fn toggle_route(&self, peer: &str, route: &Route) -> Result<(), ProviderError> {
        let path = route.path.iter().map(String::as_str);
        let resource = self.api.get::<Map<String, Value>>(path.clone(), &[]).await?;
        let unchanged = match route.path.as_slice() {
            [_, network, _, _] => {
                let routers = self.api.get::<Vec<Router>>(["networks", network, "routers"], &[]).await?;
                !routers.is_empty() && routers.iter().all(|router| router.is_exclusive_to(peer)) && routers.iter().any(|router| router.enabled)
            }
            _ =>
                resource.get("peer").and_then(Value::as_str) == Some(peer)
                    && ["domains", "peer_groups"].iter().all(|field| resource.get(*field).is_none_or(|value| value.is_null() || value.as_array().is_some_and(Vec::is_empty))),
        };
        let address = resource.get("address").or_else(|| resource.get("network")).and_then(Value::as_str);
        (unchanged && address.and_then(Route::range) == Some(route.range)).ok_or_else(|| self.provider().refuse(route.range, "the address or its routers changed"))?;
        let update = resource.into_iter().filter(|(field, _)| !matches!(field.as_str(), "domains" | "peer_groups")).map(|(field, value)| {
            let value = match (field.as_str(), value) {
                ("enabled", _) => (!route.enabled).into(),
                ("groups", Value::Array(groups)) => groups.into_iter().map(|group| group.get("id").cloned().unwrap_or(group)).collect(),
                (_, value) => value,
            };
            (field, value)
        });
        self.api.submit(Method::PUT, path, Some(&update.collect::<Map<_, _>>())).await
    }
}

#[async_trait]
impl Scope for Client {
    fn provider(&self) -> Provider { Provider::Netbird }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.account.clone())) }
}

#[async_trait]
impl Supplier<Peer> for Client {
    fn list(&self) -> Discovery<'_, Peer> {
        let listed = self.with_routes(self.api.get::<Vec<PeerDetails>>(["peers"], &[]));
        listed.map_ok(|(peers, routes)| stream::iter(peers.into_iter().map(move |peer| Ok(peer.into_observation(routes.as_deref()))))).try_flatten_stream().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Peer>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => {
                let (peer, routes) = self.with_routes(self.api.find::<PeerDetails>(["peers", id])).await?;
                Ok(peer.map(|peer| peer.into_observation(routes.as_deref())))
            }
            Lookup::Owner(_) => Ok(None),
        }
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Peer>, change: &<Peer as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (peer, groups) = (found.identity.id.as_str(), &found.observed.groups);
        let networks = self.networks().await?;
        let routes = self.routes(&networks).await?;
        let current = Route::for_peer(&routes, peer, groups);
        let wanted = current.after(change);
        let withdrawn = routes.iter().filter(|route| !wanted.contains(&route.range) && route.is_enabled_for(peer, groups) == Some(true)).collect::<Vec<_>>();
        let shared = withdrawn.iter().find(|route| !route.is_exclusive_to(peer));
        shared.map_or(Ok(()), |route| Err(self.provider().refuse(route.range, "other peers route it too, and would lose it. Change their network or route in NetBird")))?;
        let missing = &wanted - &current.enabled;
        let disabled = |range: &IpNet| routes.iter().find(|route| route.range == *range && route.is_exclusive_to(peer) && route.routers.iter().any(|router| router.enabled));
        let restored = missing.iter().filter_map(disabled).collect::<Vec<_>>();
        let added = &missing - &restored.iter().map(|route| route.range).collect();
        let own = self.provider().unique(peer, networks.iter().filter(|network| !added.is_empty() && network.name == peer))?;
        match own {
            Some(network) if !network.belongs_to(peer) || network.routers.iter().any(|router| !router.enabled) =>
                Err(self.provider().refuse(peer, "its route network belongs to another owner or has a disabled router")),
            Some(network) if network.routers.is_empty() => self
                .api
                .get::<Vec<Reference>>(["networks", &network.id, "resources"], &[])
                .await?
                .is_empty()
                .ok_or_else(|| self.provider().refuse(peer, "adding a router would also route existing resources")),
            _ => Ok(()),
        }?;
        let sent = async {
            for route in &restored {
                self.toggle_route(peer, route).await?;
            }
            if !added.is_empty() {
                let network_id = match own {
                    Some(network) => network.id.clone(),
                    None => self.api.write::<Reference>(Method::POST, ["networks"], &json!({ "name": peer, "description": Network::description(peer) })).await?.id,
                };
                if own.is_none_or(|network| network.routers.is_empty()) {
                    self.api.submit(Method::POST, ["networks", &network_id, "routers"], Some(&json!({ "peer": peer, "metric": 9999, "masquerade": true, "enabled": true }))).await?;
                }
                for range in &added {
                    let resource = json!({ "name": Route::name(peer, *range), "address": range, "enabled": true, "groups": [] });
                    self.api.submit(Method::POST, ["networks", &network_id, "resources"], Some(&resource)).await?;
                }
            }
            for route in &withdrawn {
                self.toggle_route(peer, route).await?;
            }
            Ok::<_, ProviderError>(None)
        };
        match sent.await {
            Err(error) if withdrawn.len() + restored.len() > 1 || !added.is_empty() => Err(error.unconfirmed()),
            result => result,
        }
    }

    async fn delete(&self, found: &Observation<Peer>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        #[derive(Deserialize)]
        struct ResourceDetails {
            name: String,
            address: String,
        }
        let peer = found.identity.id.as_str();
        let network = match &found.observed.routes {
            Some(_) => self.provider().unique(peer, self.networks().await?.into_iter().filter(|network| network.belongs_to(peer) || network.routers.iter().any(|router| router.is_peer(peer))))?,
            None => None,
        };
        match network {
            Some(network) => {
                let foreign = || self.provider().refuse(&network.id, "move the peer's other routes, resources or policies before removing it");
                (network.belongs_to(peer) && network.policies.as_ref().is_none_or(Vec::is_empty)).ok_or_else(foreign)?;
                let resources = self.api.get::<Vec<ResourceDetails>>(["networks", &network.id, "resources"], &[]).await?;
                resources.iter().all(|item| Route::range(&item.address).is_some_and(|range| item.name == Route::name(peer, range))).ok_or_else(foreign)?;
                self.api.delete(["networks", &network.id]).await?;
                self.api.delete(["peers", peer]).await.map_err(ProviderError::unconfirmed)
            }
            None => self.api.delete(["peers", peer]).await,
        }
        .map(|()| None)
    }
}

#[async_trait]
impl Peers for Client {
    async fn enrollment_keys(&self) -> Result<Vec<EnrollmentKey>, ProviderError> {
        #[derive(Deserialize)]
        struct SetupKey {
            id: String,
            name: String,
            expires: Timestamp,
            valid: bool,
        }
        let keys = self.api.get::<Vec<SetupKey>>(["setup-keys"], &[]).await?;
        Ok(keys.into_iter().map(|SetupKey { id, name, expires, valid }| EnrollmentKey { id, name, expires: (expires > Timestamp::UNIX_EPOCH).then_some(expires), usable: valid }).collect())
    }

    async fn issue_key(&self, spec: &EnrollmentKeySpec<'_>, seconds: NonZero<u64>) -> Result<IssuedKey, ProviderError> {
        let body = json!({ "name": spec.name(), "type": "one-off", "expires_in": seconds, "auto_groups": spec.groups, "usage_limit": 1, "ephemeral": spec.ephemeral });
        self.api.write(Method::POST, ["setup-keys"], &body).await
    }

    async fn revoke_key(&self, id: &str) -> Result<(), ProviderError> { self.api.delete(["setup-keys", id]).await }
}
