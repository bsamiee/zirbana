use core::net::IpAddr;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::json;
use serde_with::{NoneAsEmptyString, serde_as};
use uuid::Uuid;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Provider, ProviderError, Scope, Supplier, http};

use crate::peers::{EnrollmentKey, EnrollmentKeySpec, IssuedKey, Peer, Peers};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Netbird;

// --- [TYPES] ---------------------------------------------------------------------------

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

    fn observe(Native { id, name, ip, ipv6, connected, approval_required, disapproval_reason, groups }: Native) -> Observation<Peer> {
        let groups = groups.unwrap_or_default().into_iter().map(|group| group.id).collect();
        let peer = Peer { addresses: ipv6.into_iter().chain([ip]).collect(), groups, connected: Some(connected), approved: !approval_required, expires: None, routes: None };
        Observation { name: Some(name), failure: disapproval_reason, ..Observation::new(&id, &id, None, connected && peer.approved, peer) }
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
        let listed = stream::once(self.api.get::<Vec<Native>>(["peers"], &[]));
        listed.map_ok(|peers| stream::iter(peers.into_iter().map(|peer| Ok(Self::observe(peer))))).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Peer>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return Ok(None) };
        Ok(self.api.find(["peers", id]).await?.map(Self::observe))
    }

    fn marks(&self) -> bool { false }

    async fn delete(&self, found: &Observation<Peer>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.api.delete(["peers", &found.identity.id]).await.map(|()| None) }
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

#[serde_as]
#[derive(Deserialize)]
struct Native {
    id: String,
    name: String,
    ip: IpAddr,
    #[serde(default)]
    #[serde_as(as = "NoneAsEmptyString")]
    ipv6: Option<IpAddr>,
    connected: bool,
    #[serde(default)]
    approval_required: bool,
    #[serde(default)]
    #[serde_as(as = "NoneAsEmptyString")]
    disapproval_reason: Option<String>,
    groups: Option<Vec<Group>>,
}

#[derive(Deserialize)]
struct Group {
    id: String,
}
