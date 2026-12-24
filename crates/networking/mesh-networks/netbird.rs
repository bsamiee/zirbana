use core::net::IpAddr;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::json;
use serde_with::{DefaultOnNull, NoneAsEmptyString, serde_as};
use zirbana_accounts::{Discovery, Location, Observation, Operation, Progress, Provider, ProviderError, Scope, http};

use crate::peers::{EnrollmentId, EnrollmentKey, EnrollmentKeySpec, IssuedKey, MeshProvider, Peer, member};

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

    fn observe(&self, Native { id, name, ip, ipv6, connected }: Native) -> Observation<Peer> {
        let peer = Peer { network: self.network.clone(), addresses: ipv6.into_iter().chain([ip]).collect(), connected: Some(connected) };
        Observation { name: Some(name), ..Observation::new(&id, &id, None, connected, peer) }
    }
}

#[async_trait]
impl Scope for Client {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { const { &Location { region: None, zone: None } } }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.network.clone())) }

    async fn status(&self, _: &Operation) -> Result<Progress, ProviderError> { Ok(Progress::Finished) }
}

#[async_trait]
impl MeshProvider for Client {
    fn discover(&self) -> Discovery<'_, Peer> {
        let listed = stream::once(self.api.get::<Vec<Native>>(["peers"], &[]));
        listed.map_ok(|peers| stream::iter(peers.into_iter().map(|peer| Ok(self.observe(peer))))).try_flatten().boxed()
    }

    async fn read(&self, id: &str) -> Result<Option<Observation<Peer>>, ProviderError> { Ok(self.api.find(["peers", id]).await?.map(|peer| self.observe(peer))) }

    async fn delete(&self, peer: &Observation<Peer>) -> Result<(), ProviderError> { self.api.delete(["peers", member(PROVIDER, &self.network, &peer.observed.network, &peer.identity.id)?]).await }

    async fn create_enrollment_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<EnrollmentKey, ProviderError> {
        let EnrollmentKeySpec { description, groups, ephemeral, .. } = spec;
        let body = json!({ "name": description, "type": "one-off", "expires_in": spec.seconds(PROVIDER)?, "auto_groups": groups, "usage_limit": 1, "ephemeral": ephemeral });
        self.api.write::<IssuedKey>(Method::POST, ["setup-keys"], &body).await.map(|key| key.issued(&self.network))
    }

    async fn delete_enrollment_key(&self, key: &EnrollmentId) -> Result<(), ProviderError> { self.api.delete(["setup-keys", member(PROVIDER, &self.network, &key.network, &key.id)?]).await }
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
