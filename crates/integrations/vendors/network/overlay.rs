use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use base64::Engine;
use ipnet::IpNet;
use jiff::Timestamp;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Client, Method, RequestBuilder, StatusCode, Url};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio::time::Instant;
use zirbana::names::Name;
use zirbana::network::Network;

use crate::account::{Accounts, Provider};
use crate::errors::{Call, VendorsError, sdk};
use crate::http::{client, exchange, requested};

// --- [IDENTITY] ------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Peer {
    id: String,
    pub name: String,
    pub addresses: BTreeSet<IpAddr>,
    pub connected: Option<bool>,
    owner: Scope,
}

impl Peer {
    #[must_use]
    pub fn id(&self) -> &str { &self.id }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Scope {
    Tailscale { tailnet: String },
    Netbird { endpoint: Url },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Routes {
    #[serde(default, rename = "advertisedRoutes", deserialize_with = "serde_with::As::<serde_with::DefaultOnNull>::deserialize")]
    pub advertised: BTreeSet<IpNet>,
    #[serde(default, rename = "enabledRoutes", deserialize_with = "serde_with::As::<serde_with::DefaultOnNull>::deserialize")]
    pub enabled: BTreeSet<IpNet>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum EnrollmentId {
    Tailscale { tailnet: String, key: String },
    Netbird { endpoint: Url, key: String },
}

#[derive(Debug)]
pub struct Enrollment {
    pub identity: EnrollmentId,
    pub expires: Timestamp,
    pub credential: SecretString,
}

#[derive(Debug)]
pub enum Policy<'groups> {
    Tailscale { tags: &'groups BTreeSet<Name>, preauthorized: bool },
    Netbird { groups: &'groups BTreeSet<String> },
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
pub struct Overlay {
    network: Scope,
    client: Client,
    authorization: Authorization,
}

#[derive(Debug)]
enum Authorization {
    Token(HeaderValue),
    OAuth(Arc<OAuth>),
}

impl Authorization {
    async fn header(&self, client: &Client) -> Result<HeaderValue, VendorsError> {
        match self {
            Self::Token(authorization) => Ok(authorization.clone()),
            Self::OAuth(oauth) => oauth.header(client).await,
        }
    }
}

#[derive(Debug)]
pub(crate) struct OAuth {
    client_id: String,
    secret: SecretString,
    active: Mutex<Option<Grant>>,
}

#[derive(Debug)]
struct Grant {
    refresh_at: Instant,
    authorization: HeaderValue,
}

impl OAuth {
    pub(crate) fn new(client_id: &str, secret: &str) -> Self { Self { client_id: client_id.to_owned(), secret: SecretString::from(secret.to_owned()), active: Mutex::new(None) } }

    async fn header(&self, client: &Client) -> Result<HeaderValue, VendorsError> {
        #[derive(Deserialize)]
        struct Response {
            access_token: SecretString,
            expires_in: NonZero<u64>,
        }

        let mut active = self.active.lock().await;
        let now = Instant::now();
        match active.as_ref().filter(|grant| now < grant.refresh_at) {
            Some(grant) => Ok(grant.authorization.clone()),
            None => {
                let endpoint = tailscale_url(["oauth", "token"])?;
                let fields = [("grant_type", "client_credentials"), ("client_id", self.client_id.as_str()), ("client_secret", self.secret.expose_secret())];
                let granted = requested::<Response>(Provider::Tailscale, client.post(endpoint).form(&fields)).await?;
                let lifetime = granted.expires_in.get();
                let refresh_at =
                    now.checked_add(Duration::from_secs(lifetime - (lifetime / 10).max(1))).ok_or_else(|| sdk(Provider::Tailscale, "read the OAuth token lifetime")(lifetime.to_string()))?;
                let authorization = header(Provider::Tailscale, &format!("Bearer {}", granted.access_token.expose_secret()))?;
                *active = Some(Grant { refresh_at, authorization: authorization.clone() });
                Ok(authorization)
            }
        }
    }
}

fn header(provider: Provider, value: &str) -> Result<HeaderValue, VendorsError> {
    let mut authorization = HeaderValue::from_str(value).map_err(sdk(provider, "encode API authentication"))?;
    authorization.set_sensitive(true);
    Ok(authorization)
}

impl Overlay {
    pub async fn connect(network: &Network, accounts: &Accounts) -> Result<Self, VendorsError> {
        let accounts = accounts.scope(network.credential_scope());
        let client = client()?;
        let (network, authorization) = match network {
            Network::Tailscale { tailnet, .. } => {
                let access = match accounts.token(network.credential(), network) {
                    Ok(token) => {
                        let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{token}:"));
                        Authorization::Token(header(Provider::Tailscale, &format!("Basic {encoded}"))?)
                    }
                    Err(_) => Authorization::OAuth(accounts.tailscale(network)?),
                };
                (Scope::Tailscale { tailnet: tailnet.clone() }, access)
            }
            Network::Netbird { endpoint, .. } => {
                let token = accounts.token(network.credential(), network)?;
                (Scope::Netbird { endpoint: endpoint.clone() }, Authorization::Token(header(Provider::Netbird, &format!("Token {token}"))?))
            }
        };
        authorization.header(&client).await?;
        Ok(Self { network, client, authorization })
    }

    pub async fn peers(&self) -> Result<Vec<Peer>, VendorsError> {
        let mut peers = match &self.network {
            Scope::Tailscale { tailnet } =>
                self.fetch::<Devices>(tailscale_url(["tailnet", tailnet, "devices"])?).await?.devices.into_iter().map(|device| device.peer(self.network.clone())).collect::<Vec<_>>(),
            Scope::Netbird { endpoint } =>
                self.fetch::<Vec<NetbirdPeer>>(appended(Provider::Netbird, endpoint.clone(), ["peers"])?).await?.into_iter().map(|peer| peer.peer(self.network.clone())).collect(),
        };
        peers.sort_unstable_by(|left, right| (&left.name, &left.id).cmp(&(&right.name, &right.id)));
        Ok(peers)
    }

    pub async fn enrollment(&self, name: &Name, lifetime: Duration, ephemeral: bool, policy: Policy<'_>) -> Result<Enrollment, VendorsError> {
        let seconds = lifetime.as_secs().saturating_add(u64::from(lifetime.subsec_nanos() != 0));
        let expires = NonZero::new(seconds).ok_or_else(|| sdk(self.provider(), "issue an enrollment key")("the requested lifetime is zero"))?;
        match (&self.network, policy) {
            (Scope::Tailscale { tailnet }, Policy::Tailscale { tags, preauthorized }) => {
                let body = TailscaleKey {
                    description: name,
                    expiry_seconds: expires,
                    capabilities: Capabilities { devices: DeviceCapabilities { create: CreateDevice { ephemeral, preauthorized, reusable: false, tags: TagNames(tags) } } },
                };
                let key = self.post::<Issued>(tailscale_url(["tailnet", tailnet, "keys"])?, &body).await?;
                Ok(Enrollment { identity: EnrollmentId::Tailscale { tailnet: tailnet.clone(), key: key.id }, expires: key.expires, credential: key.key })
            }
            (Scope::Netbird { endpoint }, Policy::Netbird { groups }) => {
                let body = NetbirdKey { name, key_type: "one-off", expires_in: expires, auto_groups: groups, usage_limit: NonZero::<u64>::MIN, ephemeral };
                let key = self.post::<Issued>(appended(Provider::Netbird, endpoint.clone(), ["setup-keys"])?, &body).await?;
                Ok(Enrollment { identity: EnrollmentId::Netbird { endpoint: endpoint.clone(), key: key.id }, expires: key.expires, credential: key.key })
            }
            _ => Err(sdk(self.provider(), "issue an enrollment key")("the enrollment policy belongs to a different overlay")),
        }
    }

    pub async fn revoke(&self, enrollment: &EnrollmentId) -> Result<(), VendorsError> {
        let endpoint = match (&self.network, enrollment) {
            (Scope::Tailscale { tailnet }, EnrollmentId::Tailscale { tailnet: owner, key }) if tailnet == owner => tailscale_url(["tailnet", tailnet, "keys", key])?,
            (Scope::Netbird { endpoint }, EnrollmentId::Netbird { endpoint: owner, key }) if endpoint == owner => appended(Provider::Netbird, endpoint.clone(), ["setup-keys", key])?,
            _ => return Err(sdk(self.provider(), "revoke enrollment")("the enrollment belongs to a different overlay")),
        };
        self.delete(endpoint).await
    }

    pub async fn retire(&self, peer: &Peer) -> Result<(), VendorsError> {
        self.owns(peer)?;
        let endpoint = match &self.network {
            Scope::Tailscale { .. } => tailscale_url(["device", &peer.id])?,
            Scope::Netbird { endpoint } => appended(Provider::Netbird, endpoint.clone(), ["peers", &peer.id])?,
        };
        self.delete(endpoint).await
    }

    pub async fn routes(&self, peer: &Peer) -> Result<Routes, VendorsError> {
        let endpoint = self.routes_endpoint(peer)?;
        self.fetch(endpoint).await
    }

    pub async fn enable_routes(&self, peer: &Peer, enabled: &BTreeSet<IpNet>) -> Result<Routes, VendorsError> {
        let endpoint = self.routes_endpoint(peer)?;
        self.post(endpoint, &serde_json::json!({ "routes": enabled })).await
    }

    fn routes_endpoint(&self, peer: &Peer) -> Result<Url, VendorsError> {
        self.owns(peer)?;
        match &self.network {
            Scope::Tailscale { .. } => tailscale_url(["device", &peer.id, "routes"]),
            Scope::Netbird { .. } => Err(sdk(Provider::Netbird, "manage device route approvals")("NetBird manages routing through network and routing groups")),
        }
    }

    fn owns(&self, peer: &Peer) -> Result<(), VendorsError> {
        (peer.owner == self.network).then_some(()).ok_or_else(|| sdk(self.provider(), "identify the overlay peer")("the peer belongs to a different overlay"))
    }

    const fn provider(&self) -> Provider {
        match &self.network {
            Scope::Tailscale { .. } => Provider::Tailscale,
            Scope::Netbird { .. } => Provider::Netbird,
        }
    }

    async fn request(&self, method: Method, endpoint: Url) -> Result<(HeaderValue, RequestBuilder), VendorsError> {
        let token = self.authorization.header(&self.client).await?;
        Ok((token.clone(), self.client.request(method, endpoint).header(AUTHORIZATION, token)))
    }

    async fn fetch<T: serde::de::DeserializeOwned>(&self, endpoint: Url) -> Result<T, VendorsError> {
        let (token, request) = self.request(Method::GET, endpoint).await?;
        let outcome = requested(self.provider(), request).await;
        self.invalidate(&token, outcome.as_ref().err().and_then(VendorsError::status)).await;
        outcome
    }

    async fn post<T: serde::de::DeserializeOwned>(&self, endpoint: Url, body: &impl Serialize) -> Result<T, VendorsError> {
        let (token, request) = self.request(Method::POST, endpoint).await?;
        let outcome = requested(self.provider(), request.json(body)).await.map_err(VendorsError::mutation);
        self.invalidate(&token, outcome.as_ref().err().and_then(VendorsError::status)).await;
        outcome
    }

    async fn delete(&self, endpoint: Url) -> Result<(), VendorsError> {
        let call = Call::request(self.provider(), &endpoint);
        let (token, request) = self.request(Method::DELETE, endpoint).await?;
        let (status, body) = exchange(&call, request).await.map_err(VendorsError::mutation)?;
        self.invalidate(&token, Some(status)).await;
        match status {
            status if status.is_success() || status == StatusCode::NOT_FOUND => Ok(()),
            status => Err(VendorsError::Answered { call, status, body: String::from_utf8_lossy(&body).into_owned() }.mutation()),
        }
    }

    async fn invalidate(&self, token: &HeaderValue, status: Option<StatusCode>) {
        let (Authorization::OAuth(oauth), Some(StatusCode::UNAUTHORIZED)) = (&self.authorization, status) else { return };
        drop(oauth.active.lock().await.take_if(|grant| grant.authorization == token));
    }
}

// --- [WIRE_MODELS] ---------------------------------------------------------------------

#[derive(Deserialize)]
struct Devices {
    devices: Vec<Device>,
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

impl Device {
    fn peer(self, owner: Scope) -> Peer {
        Peer { id: self.node_id.filter(|id| !id.is_empty()).unwrap_or(self.id), name: self.hostname, addresses: self.addresses, connected: self.connected_to_control, owner }
    }
}

#[derive(Deserialize)]
struct NetbirdPeer {
    id: String,
    name: String,
    ip: IpAddr,
    #[serde(default, with = "serde_with::As::<serde_with::DefaultOnNull<serde_with::NoneAsEmptyString>>")]
    ipv6: Option<IpAddr>,
    connected: bool,
}

impl NetbirdPeer {
    fn peer(self, owner: Scope) -> Peer { Peer { id: self.id, name: self.name, addresses: core::iter::once(self.ip).chain(self.ipv6).collect(), connected: Some(self.connected), owner } }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TailscaleKey<'name> {
    description: &'name Name,
    expiry_seconds: NonZero<u64>,
    capabilities: Capabilities<'name>,
}

#[derive(Serialize)]
struct Capabilities<'groups> {
    devices: DeviceCapabilities<'groups>,
}

#[derive(Serialize)]
struct DeviceCapabilities<'groups> {
    create: CreateDevice<'groups>,
}

#[derive(Serialize)]
struct CreateDevice<'groups> {
    ephemeral: bool,
    preauthorized: bool,
    reusable: bool,
    tags: TagNames<'groups>,
}

struct TagNames<'groups>(&'groups BTreeSet<Name>);

impl Serialize for TagNames<'_> {
    fn serialize<S: serde::Serializer>(&self, encoder: S) -> Result<S::Ok, S::Error> { encoder.collect_seq(self.0.iter().map(|name| format!("tag:{name}"))) }
}

#[derive(Serialize)]
struct NetbirdKey<'groups> {
    name: &'groups Name,
    #[serde(rename = "type")]
    key_type: &'static str,
    expires_in: NonZero<u64>,
    auto_groups: &'groups BTreeSet<String>,
    usage_limit: NonZero<u64>,
    ephemeral: bool,
}

#[derive(Deserialize)]
struct Issued {
    id: String,
    key: SecretString,
    expires: Timestamp,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn tailscale_url<'path>(path: impl IntoIterator<Item = &'path str>) -> Result<Url, VendorsError> {
    let base = Url::parse("https://api.tailscale.com/api/v2/").map_err(sdk(Provider::Tailscale, "address the management API"))?;
    appended(Provider::Tailscale, base, path)
}

fn appended<'path>(provider: Provider, mut url: Url, path: impl IntoIterator<Item = &'path str>) -> Result<Url, VendorsError> {
    url.path_segments_mut().map_err(|()| sdk(provider, "address the management API")("expected a hierarchical URL"))?.pop_if_empty().extend(path);
    Ok(url)
}
