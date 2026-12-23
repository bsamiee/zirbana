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

use crate::peers::{EnrollmentKey, EnrollmentKeySpec, MeshProvider, Peer};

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
    grant: Mutex<Option<(Instant, http::Client)>>,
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
    pub fn tailnet(&self, name: &str) -> Tailnet { Tailnet { client: self.clone(), name: name.to_owned() } }

    async fn call<T>(&self, request: impl AsyncFnOnce(http::Client) -> Result<T, ProviderError>) -> Result<T, ProviderError> {
        let Some(oauth) = &self.oauth else { return request(self.api.clone()).await };
        let answer = request(oauth.authorized(&self.api).await?).await;
        if answer.as_ref().is_err_and(|error| error.status() == Some(StatusCode::UNAUTHORIZED)) {
            *oauth.grant.lock().await = None;
        }
        answer
    }
}

impl OauthClient {
    async fn authorized(&self, api: &http::Client) -> Result<http::Client, ProviderError> {
        #[derive(Deserialize)]
        struct Answer {
            access_token: SecretString,
            expires_in: NonZero<u64>,
        }

        let mut held = self.grant.lock().await;
        let now = Instant::now();
        if let Some((_, client)) = held.as_ref().filter(|(refresh_at, _)| now < *refresh_at) {
            return Ok(client.clone());
        }
        let fields = [("grant_type", "client_credentials"), ("client_id", self.id.as_str()), ("client_secret", self.secret.expose_secret())];
        let Answer { access_token, expires_in } = api.send(api.request(Method::POST, ["oauth", "token"])?.form(&fields)).await?.decode()?;
        let client = api.clone().authorized("Bearer", access_token.expose_secret())?;
        *held = now.checked_add(Duration::from_secs(expires_in.get() / 10 * 9)).map(|refresh_at| (refresh_at, client.clone()));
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
    pub async fn routes(&self, peer: &str) -> Result<Routes, ProviderError> { self.client.call(async |api| api.get(["device", peer, "routes"], &[]).await).await }

    pub async fn enable_routes(&self, peer: &str, enabled: &BTreeSet<IpNet>) -> Result<Routes, ProviderError> {
        self.client.call(async |api| api.write(Method::POST, ["device", peer, "routes"], &json!({ "routes": enabled })).await).await
    }
}

#[async_trait(?Send)]
impl MeshProvider for Tailnet {
    async fn list(&self) -> Result<BTreeSet<Peer>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            devices: Vec<Device>,
        }
        let listed = self.client.call(async |api| api.get::<Listing>(["tailnet", &self.name, "devices"], &[]).await).await?;
        let peer =
            |device: Device| Peer { name: device.hostname, id: device.node_id.filter(|id| !id.is_empty()).unwrap_or(device.id), addresses: device.addresses, connected: device.connected_to_control };
        Ok(listed.devices.into_iter().map(peer).collect())
    }

    async fn delete(&self, peer: &str) -> Result<(), ProviderError> { self.client.call(async |api| api.delete(["device", peer]).await).await }

    async fn create_enrollment_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<EnrollmentKey, ProviderError> {
        let tags = spec.groups.iter().map(|tag| format!("tag:{tag}")).collect::<Vec<_>>();
        let device = json!({ "ephemeral": spec.ephemeral, "preauthorized": true, "reusable": false, "tags": tags });
        let body = json!({ "description": spec.description, "expirySeconds": spec.seconds(PROVIDER)?, "capabilities": { "devices": { "create": device } } });
        self.client.call(async |api| api.write(Method::POST, ["tailnet", &self.name, "keys"], &body).await).await
    }

    async fn delete_enrollment_key(&self, key: &str) -> Result<(), ProviderError> { self.client.call(async |api| api.delete(["tailnet", &self.name, "keys", key]).await).await }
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
