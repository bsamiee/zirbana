use core::{net::IpAddr, num::NonZero};
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, stream};
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_with::{DefaultOnNull, serde_as};
use tokio::sync::Mutex;
use uuid::Uuid;
use zirbana_accounts::{Discovery, Guarantees, Idempotency, Lookup, MutationBatch, Observation, Operation, Owner, Ownership, Provider, ProviderError, Resource, Scope, Supplier, http};

use self::routes::Route;
use crate::peers::{Change, Peer};

// --- [MODULES] -------------------------------------------------------------------------

mod enrollment;
mod policies;
mod routes;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [GROUPS]

#[derive(PartialEq, Eq, Deserialize, Serialize)]
struct Reference {
    id: String,
}

#[derive(PartialEq, Eq, Deserialize, Serialize)]
struct Target {
    id: String,
    #[serde(rename = "type")]
    kind: String,
}

impl Target {
    fn peer(id: &str) -> Self { Self { id: id.to_owned(), kind: "peer".to_owned() } }

    fn is_peer(&self, id: &str) -> bool { self.kind == "peer" && self.id == id }
}

#[serde_as]
#[derive(Deserialize)]
struct Group {
    id: String,
    name: String,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default)]
    peers: Vec<Reference>,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default)]
    resources: Vec<Target>,
}

impl Group {
    fn owner(&self) -> Option<Uuid> { self.name.rsplit_once('-')?.1.parse().ok() }

    fn has(&self, peer: &str) -> bool { self.peers.iter().any(|member| member.id == peer) }
}

// --- [PEERS]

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
    #[serde(default)]
    dns_label: String,
    connected: bool,
    #[serde(default)]
    login_expired: bool,
    local_flags: Option<LocalFlags>,
    #[serde(default)]
    approval_required: bool,
    disapproval_reason: Option<String>,
    groups: Option<Vec<Group>>,
}

impl PeerDetails {
    fn is_at(&self, address: IpAddr) -> bool { self.ip == address || self.ipv6 == Some(address) }

    fn owner(&self) -> Option<Uuid> { self.groups.iter().flatten().find_map(Group::owner) }

    fn into_observation(self, routes: Option<&[Route]>) -> Observation<Peer> {
        let owner = self.owner().map(Owner::Request);
        let groups = self.groups.into_iter().flatten().map(|group| group.id).collect();
        let routes = routes.map(|routes| Route::for_peer(routes, &self.id, &groups));
        let peer = Peer { addresses: self.ipv6.into_iter().chain([self.ip]).collect(), groups, connected: Some(self.connected), approved: !self.approval_required, expires: None, routes };
        let failure = self
            .disapproval_reason
            .filter(|reason| !reason.is_empty())
            .or_else(|| self.login_expired.then(|| "peer login expired".to_owned()))
            .or_else(|| self.local_flags.is_some_and(|flags| flags.block_inbound).then(|| "peer blocks incoming connections".to_owned()));
        peer.observe(self.id, self.name, owner, failure)
    }
}

// --- [MANAGEMENT_API]

#[derive(Debug, Clone)]
pub struct Client {
    api: http::Client,
    endpoint: Url,
    groups: BTreeSet<String>,
    port: Option<NonZero<u16>>,
    assignment: Arc<Mutex<()>>,
}

impl Client {
    pub fn connect(endpoint: Url, token: &str) -> Result<Self, ProviderError> {
        let api = http::Client::new(Provider::Netbird, http::client()?, endpoint.clone())?.authorized("Token", token)?;
        Ok(Self { api, endpoint, groups: BTreeSet::new(), port: None, assignment: Arc::default() })
    }

    #[must_use]
    pub fn in_groups(self, groups: BTreeSet<String>) -> Self { Self { groups, ..self } }

    #[must_use]
    pub fn listening_on(self, port: NonZero<u16>) -> Self { Self { port: Some(port), ..self } }

    async fn approval(&self, peer: &str, approved: bool) -> Result<(), ProviderError> {
        #[derive(Deserialize, Serialize)]
        struct Settings {
            name: String,
            ssh_enabled: bool,
            login_expiration_enabled: bool,
            inactivity_expiration_enabled: bool,
        }
        #[derive(Serialize)]
        struct Update {
            #[serde(flatten)]
            settings: Settings,
            approval_required: bool,
        }
        let path = ["peers", peer];
        let settings = self.api.get::<Settings>(path, &[]).await?;
        self.api.submit(Method::PUT, path, Some(&Update { settings, approval_required: !approved })).await
    }
}

#[async_trait]
impl Scope for Client {
    fn provider(&self) -> Provider { Provider::Netbird }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.endpoint.as_str().trim_end_matches('/').to_owned())) }
}

#[async_trait]
impl Supplier<Peer> for Client {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Peer> {
        let response = self.with_routes(self.api.get::<Vec<PeerDetails>>(["peers"], &[]));
        response.map_ok(|(peers, routes)| stream::iter(peers.into_iter().map(move |peer| Ok(peer.into_observation(routes.as_deref()))))).try_flatten_stream().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Peer>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => {
                let (peer, routes) = self.with_routes(self.api.find::<PeerDetails>(["peers", id])).await?;
                Ok(peer.map(|peer| peer.into_observation(routes.as_deref())))
            }
            Lookup::Owner(_) => lookup.select(self.provider(), self.list()).await,
        }
    }

    async fn apply(&self, peer: &Observation<Peer>, change: &<Peer as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        match change {
            Change::Approval(approved) => self.approval(&peer.identity.id, *approved).await,
            Change::Routes(edits) => self.change_routes(peer, edits).await,
        }
        .map(|()| None)
    }

    async fn delete(&self, observation: &Observation<Peer>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let peer = observation.identity.id.as_str();
        self.require_unlinked(peer).await?;
        let networks = self.removable_networks(observation).await?;
        let remove = networks.iter().map(|id| self.api.delete(["networks", id]).map_ok(|()| None)).collect::<Vec<_>>();
        let batch = MutationBatch::default().then_each(remove).await?;
        batch.then_each([self.api.delete(["peers", peer]).map_ok(|()| None)]).await.map(|batch| batch.operation)
    }
}
