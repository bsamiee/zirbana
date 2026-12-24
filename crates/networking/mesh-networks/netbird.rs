use core::net::IpAddr;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::json;
use serde_with::{DefaultOnNull, NoneAsEmptyString, serde_as};
use uuid::Uuid;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Provider, ProviderError, Scope, Supplier, http};

use crate::peers::{EnrollmentId, EnrollmentKey, EnrollmentKeySpec, IssuedKey, Peer, Peers};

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

    fn observe(Native { id, name, ip, ipv6, connected }: Native) -> Observation<Peer> {
        let peer = Peer { addresses: ipv6.into_iter().chain([ip]).collect(), connected: Some(connected), routes: None };
        Observation { name: Some(name), ..Observation::new(&id, &id, None, connected, peer) }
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
    async fn create_enrollment_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<EnrollmentKey, ProviderError> {
        let EnrollmentKeySpec { description, groups, ephemeral, .. } = spec;
        let body = json!({ "name": description, "type": "one-off", "expires_in": spec.seconds(PROVIDER)?, "auto_groups": groups, "usage_limit": 1, "ephemeral": ephemeral });
        self.api.write::<IssuedKey>(Method::POST, ["setup-keys"], &body).await.map(|key| key.issued(&self.network))
    }

    async fn delete_enrollment_key(&self, key: &EnrollmentId) -> Result<(), ProviderError> { self.api.delete(["setup-keys", key.within(PROVIDER, &self.network)?]).await }
}

#[serde_as]
#[derive(Deserialize)]
struct Native {
    id: String,
    name: String,
    ip: IpAddr,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull<NoneAsEmptyString>")]
    ipv6: Option<IpAddr>,
    connected: bool,
}
