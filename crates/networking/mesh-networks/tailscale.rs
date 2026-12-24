use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use reqwest::{Method, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_with::{DefaultOnNull, serde_as};
use tokio::sync::Mutex;
use tokio::time::Instant;
use zirbana_accounts::{Discovery, Location, Observation, Operation, Progress, Provider, ProviderError, Scope, http};

use crate::peers::{EnrollmentId, EnrollmentKey, EnrollmentKeySpec, IssuedKey, MeshProvider, Peer, member};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Tailscale;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

#[derive(Debug, Clone, Copy)]
pub enum Credential<'credential> {
    AccessToken(&'credential str),
    OauthClient { id: &'credential str, secret: &'credential str },
}

#[derive(Debug, Clone)]
pub struct Client {
    api: http::Client,
    oauth: Option<Arc<OauthClient>>,
}

#[derive(Debug)]
struct OauthClient {
    id: String,
    secret: SecretString,
    grant: Mutex<Option<(Instant, Arc<http::Client>)>>,
}

impl Client {
    pub fn connect(credential: Credential<'_>) -> Result<Self, ProviderError> {
        let api = http::Client::hosted(PROVIDER, "https://api.tailscale.com/api/v2/")?;
        match credential {
            Credential::AccessToken(token) => api.authorized("Bearer", token).map(|authorized| Self { api: authorized, oauth: None }),
            Credential::OauthClient { id, secret } => Ok(Self { api, oauth: Some(Arc::new(OauthClient { id: id.to_owned(), secret: secret.into(), grant: Mutex::default() })) }),
        }
    }

    #[must_use]
    pub fn tailnet(&self, name: &str) -> Tailnet { Tailnet { client: self.clone(), name: name.to_owned() } }

    async fn call<T>(&self, request: impl AsyncFnOnce(http::Client) -> Result<T, ProviderError>) -> Result<T, ProviderError> {
        let Some(oauth) = &self.oauth else { return request(self.api.clone()).await };
        let grant = oauth.authorized(&self.api).await?;
        let answer = request((*grant).clone()).await;
        if answer.as_ref().is_err_and(|error| error.status() == Some(StatusCode::UNAUTHORIZED)) {
            drop(oauth.grant.lock().await.take_if(|(_, held)| Arc::ptr_eq(&grant, held)));
        }
        answer
    }
}

impl OauthClient {
    async fn authorized(&self, api: &http::Client) -> Result<Arc<http::Client>, ProviderError> {
        #[derive(Deserialize)]
        struct Answer {
            access_token: SecretString,
            expires_in: NonZero<u64>,
        }

        let mut held = self.grant.lock().await;
        let now = Instant::now();
        if let Some((_, client)) = held.as_ref().filter(|(refresh_at, _)| now < *refresh_at) {
            return Ok(Arc::clone(client));
        }
        let fields = [("grant_type", "client_credentials"), ("client_id", self.id.as_str()), ("client_secret", self.secret.expose_secret())];
        let Answer { access_token, expires_in } = api.send(api.request(Method::POST, ["oauth", "token"])?.form(&fields)).await?.decode()?;
        let lifetime = expires_in.get();
        let client = Arc::new(api.clone().authorized("Bearer", access_token.expose_secret())?);
        *held = now.checked_add(Duration::from_secs(lifetime - (lifetime / 10).max(1))).map(|refresh_at| (refresh_at, Arc::clone(&client)));
        Ok(client)
    }
}

// --- [TAILNETS]

#[derive(Debug, Clone)]
pub struct Tailnet {
    client: Client,
    name: String,
}

impl Tailnet {
    fn member<'id>(&self, network: &str, id: &'id str) -> Result<&'id str, ProviderError> { member(PROVIDER, &self.name, network, id) }

    fn observe(&self, device: Device) -> Observation<Peer> {
        let id = device.node_id.filter(|id| !id.is_empty()).unwrap_or(device.id);
        let peer = Peer { network: self.name.clone(), addresses: device.addresses, connected: device.connected_to_control };
        Observation { name: Some(device.hostname), ..Observation::new(&id, &id, None, peer.connected != Some(false), peer) }
    }

    pub async fn routes(&self, peer: &Observation<Peer>) -> Result<Routes, ProviderError> {
        let id = self.member(&peer.observed.network, &peer.identity.id)?;
        self.client.call(async |api| api.get(["device", id, "routes"], &[]).await).await
    }

    pub async fn enable_routes(&self, peer: &Observation<Peer>, enabled: &BTreeSet<IpNet>) -> Result<Routes, ProviderError> {
        let id = self.member(&peer.observed.network, &peer.identity.id)?;
        let path = ["device", id, "routes"];
        let routes = enabled.iter().map(IpNet::trunc).collect::<BTreeSet<_>>();
        self.client
            .call(async |api| {
                api.submit(Method::POST, path, Some(&json!({ "routes": routes }))).await?;
                api.get(path, &[]).await.map_err(ProviderError::unconfirmed)
            })
            .await
    }
}

#[async_trait]
impl Scope for Tailnet {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { const { &Location { region: None, zone: None } } }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.name.clone())) }

    async fn status(&self, _: &Operation) -> Result<Progress, ProviderError> { Ok(Progress::Finished) }
}

#[async_trait]
impl MeshProvider for Tailnet {
    fn discover(&self) -> Discovery<'_, Peer> {
        #[derive(Deserialize)]
        struct Listing {
            devices: Vec<Device>,
        }
        let listed = stream::once(self.client.call(async |api| api.get::<Listing>(["tailnet", &self.name, "devices"], &[]).await));
        listed.map_ok(|listing| stream::iter(listing.devices.into_iter().map(|device| Ok(self.observe(device))))).try_flatten().boxed()
    }

    async fn read(&self, id: &str) -> Result<Option<Observation<Peer>>, ProviderError> {
        let found = self.client.call(async |api| api.find::<Device>(["device", id]).await).await?;
        Ok(found.map(|device| self.observe(device)))
    }

    async fn delete(&self, peer: &Observation<Peer>) -> Result<(), ProviderError> {
        let id = self.member(&peer.observed.network, &peer.identity.id)?;
        self.client.call(async |api| api.delete(["device", id]).await).await
    }

    async fn create_enrollment_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<EnrollmentKey, ProviderError> {
        let tags = spec.groups.iter().map(|tag| format!("tag:{}", tag.strip_prefix("tag:").unwrap_or(tag))).collect::<BTreeSet<_>>();
        let device = json!({ "ephemeral": spec.ephemeral, "preauthorized": true, "reusable": false, "tags": tags });
        let body = json!({ "description": spec.description, "expirySeconds": spec.seconds(PROVIDER)?, "capabilities": { "devices": { "create": device } } });
        self.client.call(async |api| api.write::<IssuedKey>(Method::POST, ["tailnet", &self.name, "keys"], &body).await).await.map(|key| key.issued(&self.name))
    }

    async fn delete_enrollment_key(&self, key: &EnrollmentId) -> Result<(), ProviderError> {
        let id = self.member(&key.network, &key.id)?;
        self.client.call(async |api| api.delete(["tailnet", &self.name, "keys", id]).await).await
    }
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Routes {
    #[serde(rename = "advertisedRoutes")]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub advertised: BTreeSet<IpNet>,
    #[serde(rename = "enabledRoutes")]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub enabled: BTreeSet<IpNet>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    id: String,
    node_id: Option<String>,
    hostname: String,
    addresses: BTreeSet<IpAddr>,
    connected_to_control: Option<bool>,
}
