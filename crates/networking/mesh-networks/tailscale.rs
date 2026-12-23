use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ipnet::IpNet;
use reqwest::{Method, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_with::{DefaultOnNull, serde_as};
use tokio::sync::Mutex;
use tokio::time::Instant;
use zirbana_accounts::{Provider, ProviderError, http};

use crate::peers::{EnrollmentId, EnrollmentKey, EnrollmentKeySpec, IssuedKey, MeshProvider, Peer, Scope};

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
            Credential::AccessToken(token) => api.authorized("Basic", &STANDARD.encode(format!("{token}:"))).map(|authorized| Self { api: authorized, oauth: None }),
            Credential::OauthClient { id, secret } => Ok(Self { api, oauth: Some(Arc::new(OauthClient { id: id.to_owned(), secret: secret.into(), grant: Mutex::default() })) }),
        }
    }

    #[must_use]
    pub fn tailnet(&self, name: &str) -> Tailnet { Tailnet { client: self.clone(), scope: Scope { provider: PROVIDER, network: name.to_owned() } } }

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
    scope: Scope,
}

impl Tailnet {
    pub async fn routes(&self, peer: &Peer) -> Result<Routes, ProviderError> {
        let id = self.scope.resource(&peer.scope, &peer.id)?;
        self.client.call(async |api| api.get(["device", id, "routes"], &[]).await).await
    }

    pub async fn enable_routes(&self, peer: &Peer, enabled: &BTreeSet<IpNet>) -> Result<Routes, ProviderError> {
        let id = self.scope.resource(&peer.scope, &peer.id)?;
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

#[async_trait(?Send)]
impl MeshProvider for Tailnet {
    async fn list(&self) -> Result<BTreeSet<Peer>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            devices: Vec<Device>,
        }
        let listed = self.client.call(async |api| api.get::<Listing>(["tailnet", &self.scope.network, "devices"], &[]).await).await?;
        let peer = |device: Device| Peer {
            name: device.hostname,
            id: device.node_id.filter(|id| !id.is_empty()).unwrap_or(device.id),
            addresses: device.addresses,
            connected: device.connected_to_control,
            scope: self.scope.clone(),
        };
        Ok(listed.devices.into_iter().map(peer).collect())
    }

    async fn delete(&self, peer: &Peer) -> Result<(), ProviderError> {
        let id = self.scope.resource(&peer.scope, &peer.id)?;
        self.client.call(async |api| api.delete(["device", id]).await).await
    }

    async fn create_enrollment_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<EnrollmentKey, ProviderError> {
        let tags = spec.groups.iter().map(|tag| format!("tag:{}", tag.strip_prefix("tag:").unwrap_or(tag))).collect::<BTreeSet<_>>();
        let device = json!({ "ephemeral": spec.ephemeral, "preauthorized": true, "reusable": false, "tags": tags });
        let body = json!({ "description": spec.description, "expirySeconds": spec.seconds(PROVIDER)?, "capabilities": { "devices": { "create": device } } });
        self.client.call(async |api| api.write::<IssuedKey>(Method::POST, ["tailnet", &self.scope.network, "keys"], &body).await).await.map(|key| key.issued(&self.scope))
    }

    async fn delete_enrollment_key(&self, key: &EnrollmentId) -> Result<(), ProviderError> {
        let id = self.scope.resource(&key.scope, &key.id)?;
        self.client.call(async |api| api.delete(["tailnet", &self.scope.network, "keys", id]).await).await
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
