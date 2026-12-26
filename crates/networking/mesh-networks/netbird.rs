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
}

#[derive(Deserialize)]
struct Network<Routers = Arc<[Router]>> {
    id: String,
    name: String,
    routers: Routers,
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

    fn is_exclusive_to(&self, peer: &str) -> bool { self.routers.iter().all(|router| router.is_peer(peer)) }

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
struct PeerDetails {
    id: String,
    name: String,
    ip: IpAddr,
    ipv6: Option<IpAddr>,
    connected: bool,
    approval_required: bool,
    disapproval_reason: Option<String>,
    groups: Option<Vec<Reference>>,
}

impl PeerDetails {
    fn into_observation(self, routes: Option<&[Route]>) -> Observation<Peer> {
        let groups = self.groups.into_iter().flatten().map(|group| group.id).collect();
        let routes = routes.map(|routes| Route::for_peer(routes, &self.id, &groups));
        let peer = Peer { addresses: self.ipv6.into_iter().chain([self.ip]).collect(), groups, connected: Some(self.connected), approved: !self.approval_required, expires: None, routes };
        let failure = self.disapproval_reason.filter(|reason| !reason.is_empty());
        Observation { name: Some(self.name), failure, ..Observation::new(self.id.clone(), self.id, None, self.connected && peer.approved, peer) }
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
        let resolved = networks?.into_iter().map(|Network { id, name, routers }| {
            let routers = routers.into_iter().flatten().map(|router_id| by_id.get(&router_id).cloned()).collect::<Option<_>>().ok_or_else(|| ProviderError::incomplete(self.provider(), &id))?;
            Ok(Network { id, name, routers })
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
            let range = address.parse::<IpNet>().or_else(|_| address.parse::<IpAddr>().map(IpNet::from)).ok()?.trunc();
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

    async fn toggle_route(&self, route: &Route) -> Result<(), ProviderError> {
        let path = route.path.iter().map(String::as_str);
        let resource = self.api.get::<Map<String, Value>>(path.clone(), &[]).await?;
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
        let own = networks.iter().find(|network| network.name == peer);
        let is_usable = added.is_empty() || own.is_none_or(|network| network.routers.iter().all(|router| router.is_peer(peer) && router.enabled));
        is_usable.ok_or_else(|| self.provider().refuse(peer, "the network of its routes has a disabled router or one of other peers"))?;
        let sent = async {
            for route in withdrawn.iter().chain(&restored) {
                self.toggle_route(route).await?;
            }
            if !added.is_empty() {
                let network_id = match own {
                    Some(network) => network.id.clone(),
                    None => self.api.write::<Reference>(Method::POST, ["networks"], &json!({ "name": peer, "description": found.name })).await?.id,
                };
                if own.is_none_or(|network| network.routers.is_empty()) {
                    self.api.submit(Method::POST, ["networks", &network_id, "routers"], Some(&json!({ "peer": peer, "metric": 9999, "masquerade": true, "enabled": true }))).await?;
                }
                for range in &added {
                    let resource = json!({ "name": format!("{peer}-{range}"), "address": range, "enabled": true, "groups": [] });
                    self.api.submit(Method::POST, ["networks", &network_id, "resources"], Some(&resource)).await?;
                }
            }
            Ok::<_, ProviderError>(None)
        };
        match sent.await {
            Err(error) if withdrawn.len() + restored.len() > 1 || !added.is_empty() => Err(error.unconfirmed()),
            result => result,
        }
    }

    async fn delete(&self, found: &Observation<Peer>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let peer = found.identity.id.as_str();
        match self.api.delete(["peers", peer]).await {
            Err(refused) if refused.status() == Some(StatusCode::PRECONDITION_FAILED) => {
                let mut networks = self.networks().await?.into_iter().filter(|network| network.routers.iter().any(|router| router.is_peer(peer)));
                match (networks.next(), networks.next()) {
                    (Some(network), None) if network.name == peer && network.routers.iter().all(|router| router.is_peer(peer)) => {
                        self.api.delete(["networks", &network.id]).await?;
                        self.api.delete(["peers", peer]).await.map_err(ProviderError::unconfirmed)
                    }
                    _ => Err(refused),
                }
            }
            result => result,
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
