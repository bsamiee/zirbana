use core::{net::IpAddr, num::NonZero};
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{lock::Mutex, stream::BoxStream};
use reqwest::{Method, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use serde_with::DefaultOnNull;
use uuid::Uuid;
use zirbana_accounts::{Guarantees, Idempotency, Kind, Lookup, Mutations, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Resource, Scope, http};

use self::routes::Routing;
use crate::peers::{Change, Peer};

// --- [MODULES] -------------------------------------------------------------------------

mod enrollment;
mod policies;
#[expect(unnameable_types, reason = "only the contract of the suppliers names what is read beside a native object")]
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Netbird;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [GROUPS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Reference {
    id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Target {
    id: String,
    #[serde(rename = "type")]
    kind: String,
}

impl Target {
    fn peer(id: &str) -> Self { Self { id: id.to_owned(), kind: "peer".to_owned() } }
}

#[serde_with::apply(Vec => #[serde_as(as = "DefaultOnNull")] #[serde(default)])]
#[serde_with::serde_as]
#[derive(Debug, Clone, Deserialize)]
struct Group {
    id: String,
    name: String,
    peers: Vec<Reference>,
    resources: Vec<Target>,
}

impl Group {
    fn owner(&self) -> Option<Uuid> { self.name.rsplit_once('-')?.1.parse().ok() }

    fn has(&self, peer: &str) -> bool { self.peers.iter().any(|member| member.id == peer) }
}

// --- [MANAGEMENT_API]

#[derive(Debug, Clone)]
pub struct Client {
    api: http::Client,
    groups: BTreeSet<String>,
    port: Option<NonZero<u16>>,
    assignment: Arc<Mutex<()>>,
}

impl Client {
    pub fn connect(endpoint: Url, token: &str) -> Result<Self, ProviderError> {
        let api = http::Client::new(PROVIDER, http::client()?, endpoint)?.authorized("Token", token)?;
        Ok(Self { api, groups: BTreeSet::new(), port: None, assignment: Arc::default() })
    }

    pub fn in_groups(self, groups: BTreeSet<String>) -> Self { Self { groups, ..self } }

    pub fn listening_on(self, port: NonZero<u16>) -> Self { Self { port: Some(port), ..self } }
}

#[async_trait]
impl Scope for Client {
    fn provider(&self) -> Provider { PROVIDER }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.api.url([])?.into())) }
}

#[async_trait]
impl Natives<PeerDetails> for Client {
    type Endpoint = ();

    fn rows(&self, (): (), _: Option<Lookup<'_>>) -> BoxStream<'_, Result<PeerDetails, ProviderError>> { self.api.rows(["peers"], []) }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<PeerDetails>, ProviderError> { self.api.find(["peers", id]).await }

    async fn erase<T: Sync>(&self, (): (), found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { self.api.delete(["peers", &found.identity.id]).await }
}

// --- [PEERS]

#[derive(Debug, Clone, Deserialize)]
pub struct PeerDetails {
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

#[derive(Debug, Clone, Deserialize)]
struct LocalFlags {
    #[serde(default)]
    block_inbound: bool,
}

impl PeerDetails {
    fn owner(&self) -> Option<Uuid> { self.groups.iter().flatten().find_map(Group::owner) }
}

#[async_trait]
impl Kind<Client> for Peer {
    type Native = PeerDetails;
    type Related = Option<Routing>;

    const ENDPOINT: () = ();
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    async fn related(client: &Client, _: &[PeerDetails]) -> Result<Option<Routing>, ProviderError> {
        match client.routing().await {
            Err(error) if matches!(error.status(), Some(StatusCode::FORBIDDEN | StatusCode::NOT_FOUND)) => Ok(None),
            routing => routing.map(Some),
        }
    }

    fn observe(_: &Client, native: PeerDetails, routing: &Option<Routing>) -> Result<Observation<Self>, ProviderError> {
        let owner = native.owner().map(Owner::Request);
        let groups = native.groups.into_iter().flatten().map(|group| group.id).collect();
        let routes = routing.as_ref().map(|routing| routing.through(&native.id, &groups));
        let peer = Self { addresses: native.ipv6.into_iter().chain([native.ip]).collect(), groups, connected: Some(native.connected), approved: !native.approval_required, expires: None, routes };
        let obstacles = [
            native.disapproval_reason.filter(|reason| !reason.is_empty()),
            native.login_expired.then(|| "peer login expired".to_owned()),
            native.local_flags.is_some_and(|flags| flags.block_inbound).then(|| "peer blocks incoming connections".to_owned()),
        ];
        Ok(peer.observed(native.id, native.name, owner, obstacles))
    }

    async fn apply(client: &Client, peer: &Observation<Self>, change: &<Self as Resource>::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        const RETAINED: [&str; 4] = ["name", "ssh_enabled", "login_expiration_enabled", "inactivity_expiration_enabled"];
        match change {
            Change::Approval(approved) => {
                let path = ["peers", peer.identity.id.as_str()];
                let settings = client.api.get::<Map<String, Value>>(path, &[]).await?.into_iter().filter(|(field, _)| RETAINED.contains(&field.as_str()));
                client.api.submit(Method::PUT, path, Some(&settings.chain([("approval_required".to_owned(), (!approved).into())]).collect::<Map<_, _>>())).await
            }
            Change::Routes(edits) => client.change_routes(peer, edits).await,
        }
    }

    async fn check_removal(client: &Client, peer: &Observation<Self>) -> Result<(), ProviderError> { client.require_unlinked(&peer.identity.id).await }

    async fn delete(client: &Client, peer: &Observation<Self>, request: Uuid) -> Result<Operation, ProviderError> {
        let routing = <Self as Kind<Client>>::related(client, &[]).await?.unwrap_or_default();
        let networks = routing.removable(&peer.identity.id)?;
        Mutations::new().then_each(networks.into_iter().map(|id| client.api.delete(["networks", id]))).then([client.erase((), peer, request)]).await
    }
}
