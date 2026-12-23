use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ipnet::IpNet;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Method, RequestBuilder, StatusCode, Url};
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_with::{DefaultOnNull, serde_as};
use tokio::sync::Mutex;
use tokio::time::Instant;
use zirbana_accounts::{Provider, ProviderError, http};

use crate::peers::{EnrollmentKey, EnrollmentKeySpec, Peer};

// --- [VALUES] --------------------------------------------------------------------------

const ENDPOINT: &str = "https://api.tailscale.com/api/v2/";

const PROVIDER: Provider = Provider::Tailscale;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Credential<'credential> {
    AccessToken(&'credential str),
    OauthClient { id: &'credential str, secret: &'credential str },
}

#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    authorization: Authorization,
}

#[derive(Debug, Clone)]
enum Authorization {
    AccessToken(HeaderValue),
    OauthClient(Arc<OauthClient>),
}

#[derive(Debug)]
struct OauthClient {
    id: String,
    secret: SecretString,
    grant: Mutex<Option<Grant>>,
}

#[derive(Debug)]
struct Grant {
    refresh_at: Instant,
    authorization: HeaderValue,
}

impl Client {
    pub fn connect(credential: Credential<'_>) -> Result<Self, ProviderError> {
        let authorization = match credential {
            Credential::AccessToken(token) => {
                let mut header = HeaderValue::from_str(&format!("Basic {}", STANDARD.encode(format!("{token}:")))).map_err(ProviderError::sdk(PROVIDER, "encode API authentication"))?;
                header.set_sensitive(true);
                Authorization::AccessToken(header)
            }
            Credential::OauthClient { id, secret } => Authorization::OauthClient(Arc::new(OauthClient { id: id.to_owned(), secret: SecretString::from(secret.to_owned()), grant: Mutex::new(None) })),
        };
        Ok(Self { http: http::client()?, authorization })
    }

    #[must_use]
    pub fn tailnet(&self, name: &str) -> Tailnet { Tailnet { client: self.clone(), name: name.to_owned() } }

    async fn request<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>) -> Result<(RequestBuilder, HeaderValue), ProviderError> {
        let authorization = match &self.authorization {
            Authorization::AccessToken(header) => header.clone(),
            Authorization::OauthClient(client) => client.header(&self.http).await?,
        };
        Ok((self.http.request(method, endpoint(path)?).header(AUTHORIZATION, authorization.clone()), authorization))
    }

    async fn checked<T>(&self, used: &HeaderValue, outcome: Result<T, ProviderError>) -> Result<T, ProviderError> {
        if let (Authorization::OauthClient(client), Some(StatusCode::UNAUTHORIZED)) = (&self.authorization, outcome.as_ref().err().and_then(ProviderError::status)) {
            drop(client.grant.lock().await.take_if(|grant| grant.authorization == used));
        }
        outcome
    }
}

impl OauthClient {
    async fn header(&self, client: &reqwest::Client) -> Result<HeaderValue, ProviderError> {
        #[derive(Deserialize)]
        struct Answer {
            access_token: SecretString,
            expires_in: NonZero<u64>,
        }

        let mut held = self.grant.lock().await;
        let now = Instant::now();
        if let Some(grant) = held.as_ref().filter(|grant| now < grant.refresh_at) {
            return Ok(grant.authorization.clone());
        }
        let fields = [("grant_type", "client_credentials"), ("client_id", self.id.as_str()), ("client_secret", self.secret.expose_secret())];
        let Answer { access_token, expires_in } = http::read(PROVIDER, client.post(endpoint(["oauth", "token"])?).form(&fields)).await?;
        let lifetime = expires_in.get();
        let refresh_at = now.checked_add(Duration::from_secs(lifetime - (lifetime / 10).max(1))).ok_or_else(|| ProviderError::sdk(PROVIDER, "read the OAuth token lifetime")(lifetime.to_string()))?;
        let authorization = http::bearer(PROVIDER, access_token.expose_secret())?;
        *held = Some(Grant { refresh_at, authorization: authorization.clone() });
        Ok(authorization)
    }
}

#[derive(Debug, Clone)]
pub struct Tailnet {
    client: Client,
    name: String,
}

impl Tailnet {
    // --- [PEERS]

    pub(crate) async fn list(&self) -> Result<BTreeSet<Peer>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            devices: Vec<Device>,
        }
        let Listing { devices } = self.read(["tailnet", &self.name, "devices"]).await?;
        Ok(devices
            .into_iter()
            .map(|device| Peer { name: device.hostname, id: device.node_id.filter(|id| !id.is_empty()).unwrap_or(device.id), addresses: device.addresses, connected: device.connected_to_control })
            .collect())
    }

    pub(crate) async fn delete_peer(&self, id: &str) -> Result<(), ProviderError> { self.delete(["device", id]).await }

    // --- [AUTH_KEYS]

    pub(crate) async fn create_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<EnrollmentKey, ProviderError> {
        let tags = spec.groups.iter().map(|tag| format!("tag:{tag}")).collect::<Vec<_>>();
        let device = json!({ "ephemeral": spec.ephemeral, "preauthorized": true, "reusable": false, "tags": tags });
        let body = json!({ "description": spec.description, "expirySeconds": spec.seconds(PROVIDER)?, "capabilities": { "devices": { "create": device } } });
        self.write(["tailnet", &self.name, "keys"], &body).await
    }

    pub(crate) async fn delete_key(&self, id: &str) -> Result<(), ProviderError> { self.delete(["tailnet", &self.name, "keys", id]).await }

    // --- [ROUTES]

    pub async fn routes(&self, peer: &str) -> Result<Routes, ProviderError> { self.read(["device", peer, "routes"]).await }

    pub async fn enable_routes(&self, peer: &str, enabled: &BTreeSet<IpNet>) -> Result<Routes, ProviderError> { self.write(["device", peer, "routes"], &json!({ "routes": enabled })).await }

    // --- [REQUESTS]

    async fn read<'path, T>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        let (request, used) = self.client.request(Method::GET, path).await?;
        self.client.checked(&used, http::read(PROVIDER, request).await).await
    }

    async fn write<'path, T>(&self, path: impl IntoIterator<Item = &'path str>, body: &serde_json::Value) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        let (request, used) = self.client.request(Method::POST, path).await?;
        self.client.checked(&used, http::write(PROVIDER, request.json(body)).await).await.map(|(_, value)| value)
    }

    async fn delete<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<(), ProviderError> {
        let (request, used) = self.client.request(Method::DELETE, path).await?;
        self.client.checked(&used, http::delete(PROVIDER, request).await).await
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn endpoint<'path>(path: impl IntoIterator<Item = &'path str>) -> Result<Url, ProviderError> {
    let mut url = Url::parse(ENDPOINT).map_err(ProviderError::sdk(PROVIDER, "address the management API"))?;
    url.path_segments_mut().map_err(|()| ProviderError::sdk(PROVIDER, "address the management API")("expected a hierarchical URL"))?.pop_if_empty().extend(path);
    Ok(url)
}
