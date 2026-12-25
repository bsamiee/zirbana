use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::join;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream};
use ipnet::IpNet;
use jiff::Timestamp;
use reqwest::{Method, StatusCode, Url};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::{CONCURRENT_READS, Discovery, Lookup, Observation, Operation, Provider, ProviderError, Resource, Scope, Supplier, http};

use crate::peers::{EnrollmentKey, EnrollmentKeySpec, IssuedKey, Peer, Peers, Routes};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Netbird;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ROUTES]

#[derive(Debug, Clone, Deserialize)]
struct Router {
    id: String,
    peer: Option<String>,
    peer_groups: Option<BTreeSet<String>>,
    enabled: bool,
}

impl Router {
    fn is_of(&self, peer: &str) -> bool { self.peer.as_deref() == Some(peer) }
}

#[derive(Debug)]
struct Network {
    id: String,
    name: String,
    routers: Vec<Router>,
}

#[derive(Debug)]
struct RoutedRange {
    path: Vec<String>,
    range: IpNet,
    routers: Vec<Router>,
    enabled: bool,
    body: Map<String, Value>,
}

impl RoutedRange {
    fn enabled_on(&self, peer: &str, groups: &BTreeSet<String>) -> Option<bool> {
        let leading = self.routers.iter().filter(|router| router.is_of(peer) || router.peer_groups.as_ref().is_some_and(|routing| !routing.is_disjoint(groups)));
        leading.map(|router| self.enabled && router.enabled).max()
    }

    fn is_only_of(&self, peer: &str) -> bool { self.routers.iter().all(|router| router.is_of(peer)) }
}

#[derive(Deserialize)]
struct NetworkResource {
    id: String,
    address: String,
    enabled: bool,
    groups: Option<Vec<Group>>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

impl NetworkResource {
    fn routed(self, network: &Network) -> Option<RoutedRange> {
        let Self { id, address, enabled, groups, rest } = self;
        let range = range(&address)?;
        let groups = groups.unwrap_or_default().into_iter().map(|group| group.id).collect::<Vec<_>>();
        let body = rest.into_iter().chain([("address".to_owned(), address.into()), ("groups".to_owned(), groups.into())]).collect();
        Some(RoutedRange { path: ["networks", &network.id, "resources", &id].map(str::to_owned).into(), range, routers: network.routers.clone(), enabled, body })
    }
}

#[derive(Deserialize)]
struct Route {
    network: Option<String>,
    domains: Option<Vec<String>>,
    #[serde(flatten)]
    router: Router,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

impl Route {
    fn routed(self) -> Option<RoutedRange> {
        let Self { network, domains, router, rest } = self;
        let network = network.filter(|_| domains.is_none_or(|domains| domains.is_empty()))?;
        let (range, enabled) = (range(&network)?, router.enabled);
        let body = rest.into_iter().chain([("network".to_owned(), network.into()), ("peer".to_owned(), router.peer.clone().into())]).collect();
        Some(RoutedRange { path: vec!["routes".to_owned(), router.id.clone()], range, routers: vec![Router { enabled: true, ..router }], enabled, body })
    }
}

fn range(address: &str) -> Option<IpNet> { address.parse::<IpNet>().or_else(|_| address.parse::<IpAddr>().map(IpNet::from)).ok().map(|range| range.trunc()) }

// --- [CLIENTS]

#[derive(Debug, Clone)]
pub struct Client {
    api: http::Client,
    network: String,
}

impl Client {
    pub fn connect(endpoint: Url, token: &str) -> Result<Self, ProviderError> {
        let network = endpoint.as_str().trim_end_matches('/').to_owned();
        Ok(Self { api: http::Client::new(PROVIDER, http::client()?, endpoint)?.authorized("Token", token)?, network })
    }

    fn observe(Native { id, name, ip, ipv6, connected, approval_required, disapproval_reason, groups }: Native, ranges: Option<&[RoutedRange]>) -> Observation<Peer> {
        let groups = groups.unwrap_or_default().into_iter().map(|group| group.id).collect::<BTreeSet<_>>();
        let routes = ranges.map(|entries| {
            let led = entries.iter().filter_map(|entry| Some((entry.range, entry.enabled_on(&id, &groups)?))).collect::<Vec<_>>();
            Routes { advertised: led.iter().map(|(range, _)| *range).collect(), enabled: led.into_iter().filter_map(|(range, enabled)| enabled.then_some(range)).collect() }
        });
        let peer = Peer { addresses: ipv6.into_iter().chain([ip]).collect(), groups, connected: Some(connected), approved: !approval_required, expires: None, routes };
        Observation { name: Some(name), failure: disapproval_reason.filter(|reason| !reason.is_empty()), ..Observation::new(&id, &id, None, connected && peer.approved, peer) }
    }

    async fn networks(&self) -> Result<Vec<Network>, ProviderError> {
        #[derive(Deserialize)]
        struct Listed {
            id: String,
            name: String,
            routers: Option<Vec<String>>,
        }
        let (networks, named) = join(self.api.get::<Vec<Listed>>(["networks"], &[]), self.api.get::<Vec<Router>>(["networks", "routers"], &[])).await;
        let named = named?.into_iter().map(|router| (router.id.clone(), router)).collect::<BTreeMap<_, _>>();
        let joined = networks?.into_iter().map(|Listed { id, name, routers }| {
            let routers = routers.unwrap_or_default().iter().map(|router| named.get(router).cloned()).collect::<Option<Vec<_>>>();
            let routers = routers.ok_or_else(|| ProviderError::incomplete(PROVIDER, &id));
            routers.map(|routers| Network { id, name, routers })
        });
        joined.collect()
    }

    async fn resources(&self, network: &Network) -> Result<Vec<RoutedRange>, ProviderError> {
        let listed = self.api.get::<Vec<NetworkResource>>(["networks", &network.id, "resources"], &[]).await?;
        Ok(listed.into_iter().filter_map(|resource| resource.routed(network)).collect())
    }

    async fn routed_ranges(&self, networks: &[Network]) -> Result<Vec<RoutedRange>, ProviderError> {
        let reads = networks.iter().filter(|network| !network.routers.is_empty()).map(|network| self.resources(network)).collect::<Vec<_>>();
        let (resources, routes) = join(stream::iter(reads).buffered(CONCURRENT_READS).try_concat(), self.api.get::<Vec<Route>>(["routes"], &[])).await;
        Ok(resources?.into_iter().chain(routes?.into_iter().filter_map(Route::routed)).collect())
    }

    async fn readable_ranges(&self) -> Result<Option<Vec<RoutedRange>>, ProviderError> {
        let read = async { self.routed_ranges(&self.networks().await?).await };
        match read.await {
            Err(error) if matches!(error.status(), Some(StatusCode::FORBIDDEN | StatusCode::NOT_FOUND)) => Ok(None),
            routed => routed.map(Some),
        }
    }

    async fn switch(&self, entry: &RoutedRange, enabled: bool) -> Result<(), ProviderError> {
        let body = entry.body.iter().map(|(field, value)| (field.clone(), value.clone())).chain([("enabled".to_owned(), enabled.into())]).collect::<Map<_, _>>();
        let path = entry.path.iter().map(String::as_str).collect::<Vec<_>>();
        self.api.submit(Method::PUT, path, Some(&body)).await
    }

    async fn add(&self, own: Option<&Network>, found: &Observation<Peer>, ranges: &[IpNet]) -> Result<(), ProviderError> {
        #[derive(Deserialize)]
        struct Made {
            id: String,
        }
        let peer = &found.identity.id;
        let network = match own {
            Some(own) => own.id.clone(),
            None => self.api.write::<Made>(Method::POST, ["networks"], &json!({ "name": peer, "description": found.name })).await?.id,
        };
        if own.is_none_or(|own| own.routers.is_empty()) {
            let router = json!({ "peer": peer, "metric": 9999, "masquerade": true, "enabled": true });
            self.api.submit(Method::POST, ["networks", &network, "routers"], Some(&router)).await?;
        }
        for range in ranges {
            let resource = json!({ "name": format!("{peer}-{range}"), "address": range, "enabled": true, "groups": [] });
            self.api.submit(Method::POST, ["networks", &network, "resources"], Some(&resource)).await?;
        }
        Ok(())
    }
}

#[async_trait]
impl Scope for Client {
    fn provider(&self) -> Provider { PROVIDER }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.network.clone())) }
}

#[async_trait]
impl Supplier<Peer> for Client {
    fn list(&self) -> Discovery<'_, Peer> {
        let listed = async {
            let (peers, routed) = join(self.api.get::<Vec<Native>>(["peers"], &[]), self.readable_ranges()).await;
            let (peers, routed) = (peers?, routed?);
            Ok::<_, ProviderError>(stream::iter(peers.into_iter().map(move |peer| Ok(Self::observe(peer, routed.as_deref())))))
        };
        listed.try_flatten_stream().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Peer>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return Ok(None) };
        let (peer, routed) = join(self.api.find(["peers", id]), self.readable_ranges()).await;
        let (peer, routed) = (peer?, routed?);
        Ok(peer.map(|peer| Self::observe(peer, routed.as_deref())))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Peer>, change: &<Peer as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let peer = found.identity.id.as_str();
        let networks = self.networks().await?;
        let routed = self.routed_ranges(&networks).await?;
        let stated = change.iter().map(|(range, enabled)| (range.trunc(), *enabled)).collect::<BTreeMap<_, _>>();
        let leading = routed.iter().filter(|entry| entry.enabled_on(peer, &found.observed.groups) == Some(true)).collect::<Vec<_>>();
        let shared = |entry: &RoutedRange| PROVIDER.refuse(entry.range, "other peers route it too, and would lose it. Change their network or route in NetBird");
        let withdrawn =
            leading.iter().filter(|entry| stated.get(&entry.range) == Some(&false)).map(|entry| entry.is_only_of(peer).ok_or_else(|| shared(entry)).map(|()| *entry)).collect::<Result<Vec<_>, _>>()?;
        let missing = stated.iter().filter(|(range, enabled)| **enabled && leading.iter().all(|entry| entry.range != **range)).map(|(range, _)| *range);
        let held = |range: &IpNet| routed.iter().find(|entry| entry.range == *range && !entry.enabled && entry.is_only_of(peer) && entry.routers.iter().any(|router| router.enabled));
        let (restored, added) = missing.partition::<Vec<_>, _>(|range| held(range).is_some());
        let own = networks.iter().find(|network| network.name == peer);
        if !added.is_empty() && own.is_some_and(|own| !own.routers.iter().all(|router| router.is_of(peer) && router.enabled)) {
            return Err(PROVIDER.refuse(peer, "the network of its routes has a disabled router or one of other peers"));
        }
        let switched = withdrawn.into_iter().map(|entry| (entry, false)).chain(restored.iter().filter_map(held).map(|entry| (entry, true))).collect::<Vec<_>>();
        let sent = async {
            for (entry, enabled) in &switched {
                self.switch(entry, *enabled).await?;
            }
            if added.is_empty() { Ok(()) } else { self.add(own, found, &added).await }
        };
        match sent.await {
            Err(error) if switched.len() > 1 || !added.is_empty() => Err(error.unconfirmed()),
            sent => sent.map(|()| None),
        }
    }

    async fn delete(&self, found: &Observation<Peer>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let peer = found.identity.id.as_str();
        match self.api.delete(["peers", peer]).await {
            Err(refused) if refused.status() == Some(StatusCode::PRECONDITION_FAILED) => {
                let routing = self.networks().await?.into_iter().filter(|network| network.routers.iter().any(|router| router.is_of(peer))).collect::<Vec<_>>();
                match &*routing {
                    [own] if own.name == peer && own.routers.iter().all(|router| router.is_of(peer)) => {
                        self.api.delete(["networks", &own.id]).await?;
                        self.api.delete(["peers", peer]).await.map_err(ProviderError::unconfirmed).map(|()| None)
                    }
                    _ => Err(refused),
                }
            }
            answer => answer.map(|()| None),
        }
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

    async fn issue_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<IssuedKey, ProviderError> {
        let body = json!({ "name": spec.name(), "type": "one-off", "expires_in": spec.seconds(PROVIDER)?, "auto_groups": spec.groups, "usage_limit": 1, "ephemeral": spec.ephemeral });
        self.api.write(Method::POST, ["setup-keys"], &body).await
    }

    async fn revoke_key(&self, id: &str) -> Result<(), ProviderError> { self.api.delete(["setup-keys", id]).await }
}

#[derive(Deserialize)]
struct Native {
    id: String,
    name: String,
    ip: IpAddr,
    ipv6: Option<IpAddr>,
    connected: bool,
    approval_required: bool,
    disapproval_reason: Option<String>,
    groups: Option<Vec<Group>>,
}

#[derive(Deserialize)]
struct Group {
    id: String,
}
