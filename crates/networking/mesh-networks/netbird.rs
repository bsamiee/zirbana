use core::net::IpAddr;
use core::num::NonZero;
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
    enabled: bool,
    routers: Vec<Router>,
}

impl RoutedRange {
    fn enabled_on(&self, peer: &str, groups: &BTreeSet<String>) -> Option<bool> {
        let leading = self.routers.iter().filter(|router| router.is_of(peer) || router.peer_groups.as_ref().is_some_and(|routing| !routing.is_disjoint(groups)));
        leading.map(|router| self.enabled && router.enabled).max()
    }

    fn is_only_of(&self, peer: &str) -> bool { self.routers.iter().all(|router| router.is_of(peer)) }

    fn led_by(ranges: &[Self], peer: &str, groups: &BTreeSet<String>) -> Routes {
        let led = ranges.iter().filter_map(|entry| Some((entry.range, entry.enabled_on(peer, groups)?)));
        Routes { advertised: led.clone().map(|(range, _)| range).collect(), enabled: led.filter_map(|(range, enabled)| enabled.then_some(range)).collect() }
    }
}

// --- [CLIENTS]

#[derive(Debug, Clone)]
pub struct Client {
    api: http::Client,
    network: String,
}

impl Client {
    pub fn connect(endpoint: Url, token: &str) -> Result<Self, ProviderError> {
        let network = endpoint.as_str().trim_end_matches('/').to_owned();
        Ok(Self { api: http::Client::new(Provider::Netbird, http::client()?, endpoint)?.authorized("Token", token)?, network })
    }

    async fn networks(&self) -> Result<Vec<Network>, ProviderError> {
        #[derive(Deserialize)]
        struct Listed {
            id: String,
            name: String,
            routers: Option<Vec<String>>,
        }
        let (networks, routers) = join(self.api.get::<Vec<Listed>>(["networks"], &[]), self.api.get::<Vec<Router>>(["networks", "routers"], &[])).await;
        let routers = routers?.into_iter().map(|router| (router.id.clone(), router)).collect::<BTreeMap<_, _>>();
        let joined = networks?.into_iter().map(|Listed { id, name, routers: named }| {
            let named = named.into_iter().flatten().map(|router| routers.get(&router).cloned()).collect::<Option<_>>();
            let named = named.ok_or_else(|| ProviderError::incomplete(Provider::Netbird, &id))?;
            Ok::<_, ProviderError>(Network { id, name, routers: named })
        });
        joined.collect()
    }

    async fn ranges(&self, networks: &[Network]) -> Result<Vec<RoutedRange>, ProviderError> {
        let routed = networks.iter().filter(|network| !network.routers.is_empty()).map(Some);
        let reads = routed.chain([None]).map(|network| self.ranges_in(network)).collect::<Vec<_>>();
        stream::iter(reads).buffered(CONCURRENT_READS).try_concat().await
    }

    async fn ranges_in(&self, network: Option<&Network>) -> Result<Vec<RoutedRange>, ProviderError> {
        #[derive(Deserialize)]
        struct Listed {
            #[serde(alias = "network")]
            address: Option<String>,
            domains: Option<Vec<String>>,
            #[serde(flatten)]
            router: Router,
        }
        let path = network.map_or_else(|| vec!["routes"], |network| vec!["networks", &network.id, "resources"]);
        let listed = self.api.get::<Vec<Listed>>(path.clone(), &[]).await?;
        let ranges = listed.into_iter().filter_map(|Listed { address, domains, router }| {
            let address = address.filter(|_| domains.is_none_or(|domains| domains.is_empty()))?;
            let range = address.parse::<IpNet>().or_else(|_| address.parse::<IpAddr>().map(IpNet::from)).ok()?.trunc();
            let path = path.iter().copied().chain([router.id.as_str()]).map(str::to_owned).collect();
            let enabled = router.enabled;
            Some(RoutedRange { path, range, enabled, routers: network.map_or_else(|| vec![Router { enabled: true, ..router }], |network| network.routers.clone()) })
        });
        Ok(ranges.collect())
    }

    async fn beside_ranges<T>(&self, peers: impl Future<Output = Result<T, ProviderError>>) -> Result<(T, Option<Vec<RoutedRange>>), ProviderError> {
        let (peers, ranges) = join(peers, async { self.ranges(&self.networks().await?).await }).await;
        let peers = peers?;
        match ranges {
            Err(error) if matches!(error.status(), Some(StatusCode::FORBIDDEN | StatusCode::NOT_FOUND)) => Ok((peers, None)),
            ranges => ranges.map(|ranges| (peers, Some(ranges))),
        }
    }

    async fn switch(&self, entry: &RoutedRange) -> Result<(), ProviderError> {
        let path = entry.path.iter().map(String::as_str).collect::<Vec<_>>();
        let held = self.api.get::<Map<String, Value>>(path.clone(), &[]).await?;
        let stated = held.into_iter().filter(|(field, _)| !matches!(field.as_str(), "domains" | "peer_groups")).map(|(field, value)| {
            let next: Value = match (field.as_str(), value) {
                ("enabled", _) => (!entry.enabled).into(),
                ("groups", Value::Array(groups)) => groups.iter().map(|group| group.get("id").unwrap_or(group).clone()).collect(),
                (_, value) => value,
            };
            (field, next)
        });
        self.api.submit(Method::PUT, path, Some(&stated.collect::<Map<_, _>>())).await
    }
}

#[async_trait]
impl Scope for Client {
    fn provider(&self) -> Provider { Provider::Netbird }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.network.clone())) }
}

#[async_trait]
impl Supplier<Peer> for Client {
    fn list(&self) -> Discovery<'_, Peer> {
        let listed = self.beside_ranges(self.api.get::<Vec<Native>>(["peers"], &[]));
        listed.map_ok(|(peers, ranges)| stream::iter(peers.into_iter().map(move |peer| Ok(peer.observed(ranges.as_deref()))))).try_flatten_stream().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Peer>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return Ok(None) };
        let (peer, ranges) = self.beside_ranges(self.api.find::<Native>(["peers", id])).await?;
        Ok(peer.map(|peer| peer.observed(ranges.as_deref())))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Peer>, change: &<Peer as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (peer, groups) = (found.identity.id.as_str(), &found.observed.groups);
        let networks = self.networks().await?;
        let ranges = self.ranges(&networks).await?;
        let held = RoutedRange::led_by(&ranges, peer, groups);
        let wanted = held.after(change);
        let withdrawn = ranges.iter().filter(|entry| entry.enabled_on(peer, groups) == Some(true) && !wanted.contains(&entry.range)).collect::<Vec<_>>();
        let shared = withdrawn.iter().find(|entry| !entry.is_only_of(peer));
        shared.map_or(Ok(()), |entry| Err(Provider::Netbird.refuse(entry.range, "other peers route it too, and would lose it. Change their network or route in NetBird")))?;
        let missing = &wanted - &held.enabled;
        let idle = |range: &IpNet| ranges.iter().find(|entry| entry.range == *range && entry.is_only_of(peer) && entry.routers.iter().any(|router| router.enabled));
        let restored = missing.iter().filter_map(idle).collect::<Vec<_>>();
        let added = missing.iter().filter(|range| idle(range).is_none()).collect::<Vec<_>>();
        let own = networks.iter().find(|network| network.name == peer);
        let is_usable = added.is_empty() || own.is_none_or(|own| own.routers.iter().all(|router| router.is_of(peer) && router.enabled));
        is_usable.ok_or_else(|| Provider::Netbird.refuse(peer, "the network of its routes has a disabled router or one of other peers"))?;
        let sent = async {
            for entry in withdrawn.iter().chain(&restored) {
                self.switch(entry).await?;
            }
            if added.is_empty() {
                return Ok::<_, ProviderError>(());
            }
            let network = match own {
                Some(own) => own.id.clone(),
                None => self.api.write::<Reference>(Method::POST, ["networks"], &json!({ "name": peer, "description": found.name })).await?.id,
            };
            if own.is_none_or(|own| own.routers.is_empty()) {
                let router = json!({ "peer": peer, "metric": 9999, "masquerade": true, "enabled": true });
                self.api.submit(Method::POST, ["networks", &network, "routers"], Some(&router)).await?;
            }
            for range in &added {
                let resource = json!({ "name": format!("{peer}-{range}"), "address": range, "enabled": true, "groups": [] });
                self.api.submit(Method::POST, ["networks", &network, "resources"], Some(&resource)).await?;
            }
            Ok(())
        };
        match sent.await {
            Err(error) if withdrawn.len() + restored.len() > 1 || !added.is_empty() => Err(error.unconfirmed()),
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

    async fn issue_key(&self, spec: &EnrollmentKeySpec<'_>, seconds: NonZero<u64>) -> Result<IssuedKey, ProviderError> {
        let body = json!({ "name": spec.name(), "type": "one-off", "expires_in": seconds, "auto_groups": spec.groups, "usage_limit": 1, "ephemeral": spec.ephemeral });
        self.api.write(Method::POST, ["setup-keys"], &body).await
    }

    async fn revoke_key(&self, id: &str) -> Result<(), ProviderError> { self.api.delete(["setup-keys", id]).await }
}

#[derive(Deserialize)]
struct Reference {
    id: String,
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
    groups: Option<Vec<Reference>>,
}

impl Native {
    fn observed(self, ranges: Option<&[RoutedRange]>) -> Observation<Peer> {
        let groups = self.groups.into_iter().flatten().map(|group| group.id).collect::<BTreeSet<_>>();
        let routes = ranges.map(|ranges| RoutedRange::led_by(ranges, &self.id, &groups));
        let peer = Peer { addresses: self.ipv6.into_iter().chain([self.ip]).collect(), groups, connected: Some(self.connected), approved: !self.approval_required, expires: None, routes };
        let failure = self.disapproval_reason.filter(|reason| !reason.is_empty());
        Observation { name: Some(self.name), failure, ..Observation::new(&self.id, &self.id, None, self.connected && peer.approved, peer) }
    }
}
