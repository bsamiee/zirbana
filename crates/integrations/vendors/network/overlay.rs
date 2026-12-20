use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use base64::Engine;
use jiff::Timestamp;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Client, Method, RequestBuilder, StatusCode, Url};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use zirbana_document::names::Name;
use zirbana_document::network::Network;

use crate::account::{Accounts, Provider};
use crate::error::{Call, VendorsError, sdk};
use crate::http::{client, exchange, requested};

// --- [IDENTITY] ------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Peer {
    id: String,
    pub name: String,
    pub addresses: BTreeSet<IpAddr>,
    pub connected: Option<bool>,
    #[serde(skip)]
    owner: Arc<Network>,
}

impl Peer {
    #[must_use]
    pub fn id(&self) -> &str { &self.id }
}

#[derive(Debug, Serialize, Deserialize)]
pub enum EnrollmentId {
    Tailscale { tailnet: String, key: String },
    Netbird { endpoint: Url, key: NonZero<u64> },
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
    network: Arc<Network>,
    client: Client,
    authorization: HeaderValue,
}

impl Overlay {
    pub async fn connect(network: &Network, accounts: &Accounts<'_>) -> Result<Self, VendorsError> {
        #[derive(Deserialize)]
        struct Grant {
            access_token: SecretString,
        }
        let accounts = accounts.scope(network.credential_scope());
        let auth = network.credential();
        let credentials = accounts.select(auth, network)?;
        let api = client()?;
        let (provider, header) = match (network, credentials.as_slice()) {
            (Network::Tailscale { .. }, [token]) => (Provider::Tailscale, format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{token}:")))),
            (Network::Netbird { .. }, [token]) => (Provider::Netbird, format!("Token {token}")),
            (Network::Tailscale { .. }, [id, secret]) => {
                let endpoint = tailscale_url(["oauth", "token"])?;
                let grant = [("grant_type", "client_credentials"), ("client_id", *id), ("client_secret", *secret)];
                let token = requested::<Grant>(Provider::Tailscale, api.post(endpoint).form(&grant)).await?.access_token;
                (Provider::Tailscale, format!("Bearer {}", token.expose_secret()))
            }
            _ => return Err(accounts.missing_credential(auth, network)),
        };
        let mut authorization = HeaderValue::from_str(&header).map_err(sdk(provider, "encode API authentication"))?;
        authorization.set_sensitive(true);
        Ok(Self { network: Arc::new(network.clone()), client: api, authorization })
    }

    pub async fn peers(&self) -> Result<Vec<Peer>, VendorsError> {
        let mut peers = match self.network.as_ref() {
            Network::Tailscale { tailnet, .. } => {
                let request = self.request(Method::GET, tailscale_url(["tailnet", tailnet, "devices"])?);
                requested::<Devices>(Provider::Tailscale, request).await?.devices.into_iter().map(|device| device.peer(Arc::clone(&self.network))).collect::<Vec<_>>()
            }
            Network::Netbird { endpoint, .. } => {
                let request = self.request(Method::GET, appended(Provider::Netbird, endpoint.clone(), ["peers"])?);
                requested::<Vec<NetbirdPeer>>(Provider::Netbird, request).await?.into_iter().map(|peer| peer.peer(Arc::clone(&self.network))).collect()
            }
        };
        peers.sort_unstable_by(|left, right| (&left.name, &left.id).cmp(&(&right.name, &right.id)));
        Ok(peers)
    }

    pub async fn enrollment(&self, name: &Name, lifetime: Duration, ephemeral: bool, policy: Policy<'_>) -> Result<Enrollment, VendorsError> {
        let seconds = lifetime.as_secs().saturating_add(u64::from(lifetime.subsec_nanos() != 0));
        let expires = NonZero::new(seconds).ok_or_else(|| sdk(self.provider(), "issue an enrollment key")("the requested lifetime is zero"))?;
        match (self.network.as_ref(), policy) {
            (Network::Tailscale { tailnet, .. }, Policy::Tailscale { tags, preauthorized }) => {
                let body = TailscaleKey {
                    description: name,
                    expiry_seconds: expires,
                    capabilities: Capabilities { devices: DeviceCapabilities { create: CreateDevice { ephemeral, preauthorized, reusable: false, tags } } },
                };
                let request = self.request(Method::POST, tailscale_url(["tailnet", tailnet, "keys"])?).json(&body);
                let key = requested::<Issued<String>>(Provider::Tailscale, request).await?;
                Ok(Enrollment { identity: EnrollmentId::Tailscale { tailnet: tailnet.clone(), key: key.id }, expires: key.expires, credential: key.key })
            }
            (Network::Netbird { endpoint, .. }, Policy::Netbird { groups }) => {
                let body = NetbirdKey { name, key_type: "one-off", expires_in: expires, auto_groups: groups, usage_limit: NonZero::<u64>::MIN, ephemeral };
                let request = self.request(Method::POST, appended(Provider::Netbird, endpoint.clone(), ["setup-keys"])?).json(&body);
                let key = requested::<Issued<NonZero<u64>>>(Provider::Netbird, request).await?;
                Ok(Enrollment { identity: EnrollmentId::Netbird { endpoint: endpoint.clone(), key: key.id }, expires: key.expires, credential: key.key })
            }
            _ => Err(sdk(self.provider(), "issue an enrollment key")("the enrollment policy belongs to a different overlay")),
        }
    }

    pub async fn revoke(&self, enrollment: &EnrollmentId) -> Result<(), VendorsError> {
        let endpoint = match (self.network.as_ref(), enrollment) {
            (Network::Tailscale { tailnet, .. }, EnrollmentId::Tailscale { tailnet: owner, key }) if tailnet == owner => tailscale_url(["tailnet", tailnet, "keys", key])?,
            (Network::Netbird { endpoint, .. }, EnrollmentId::Netbird { endpoint: owner, key }) if endpoint == owner =>
                appended(Provider::Netbird, endpoint.clone(), ["setup-keys", &key.to_string()])?,
            _ => return Err(sdk(self.provider(), "revoke enrollment")("the enrollment belongs to a different overlay")),
        };
        self.delete(endpoint).await
    }

    pub async fn retire(&self, peer: &Peer) -> Result<(), VendorsError> {
        Arc::ptr_eq(&peer.owner, &self.network).ok_or_else(|| sdk(self.provider(), "retire peer")("the peer was observed through a different overlay connection"))?;
        let endpoint = match self.network.as_ref() {
            Network::Tailscale { .. } => tailscale_url(["device", &peer.id])?,
            Network::Netbird { endpoint, .. } => appended(Provider::Netbird, endpoint.clone(), ["peers", &peer.id])?,
        };
        self.delete(endpoint).await
    }

    fn provider(&self) -> Provider {
        match self.network.as_ref() {
            Network::Tailscale { .. } => Provider::Tailscale,
            Network::Netbird { .. } => Provider::Netbird,
        }
    }

    fn request(&self, method: Method, endpoint: Url) -> RequestBuilder { self.client.request(method, endpoint).header(AUTHORIZATION, self.authorization.clone()) }

    async fn delete(&self, endpoint: Url) -> Result<(), VendorsError> {
        let call = Call::request(self.provider(), &endpoint);
        match exchange(&call, self.request(Method::DELETE, endpoint)).await? {
            (status, _) if status.is_success() || status == StatusCode::NOT_FOUND => Ok(()),
            (status, body) => Err(VendorsError::Answered { call, status, body: String::from_utf8_lossy(&body).into_owned() }),
        }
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
    fn peer(self, owner: Arc<Network>) -> Peer {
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
    fn peer(self, owner: Arc<Network>) -> Peer { Peer { id: self.id, name: self.name, addresses: core::iter::once(self.ip).chain(self.ipv6).collect(), connected: Some(self.connected), owner } }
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
    #[serde(serialize_with = "tags")]
    tags: &'groups BTreeSet<Name>,
}

fn tags<S: serde::Serializer>(names: &&BTreeSet<Name>, encoder: S) -> Result<S::Ok, S::Error> { encoder.collect_seq(names.iter().map(|name| format!("tag:{name}"))) }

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
struct Issued<Id> {
    id: Id,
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
