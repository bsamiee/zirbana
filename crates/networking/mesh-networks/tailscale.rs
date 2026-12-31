use core::{net::IpAddr, time::Duration};
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, stream, stream::BoxStream};
use ipnet::IpNet;
use jiff::Timestamp;
use reqwest::Method;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::json;
use serde_with::{NoneAsEmptyString, serde_as};
use uuid::Uuid;
use zirbana_accounts::http::{self, Grant, Issuer};
use zirbana_accounts::{Guarantees, Idempotency, Kind, Lookup, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Resource, Scope, present};

use crate::peers::{Change, Peer, Routes};

// --- [MODULES] -------------------------------------------------------------------------

mod enrollment;
mod policy;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Tailscale;

const EVERY_FIELD: &[(&str, &str)] = &[("fields", "all")];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [AUTHENTICATION]

#[derive(Debug, Clone, Copy)]
pub enum Credential<'credential> {
    AccessToken(&'credential str),
    OauthClient { id: &'credential str, secret: &'credential str },
}

#[derive(Debug, Clone)]
pub struct Client(http::Client);

impl Client {
    pub fn connect(credential: Credential<'_>) -> Result<Self, ProviderError> {
        let api = http::Client::hosted(PROVIDER, "https://api.tailscale.com/api/v2/")?;
        match credential {
            Credential::AccessToken(token) => api.authorized("Bearer", token).map(Self),
            Credential::OauthClient { id, secret } => Ok(Self(api.clone().issued(Arc::new(OauthClient { api, id: id.to_owned(), secret: secret.into() })))),
        }
    }

    pub fn tailnet(&self, name: &str, tags: BTreeSet<String>) -> Tailnet { Tailnet { api: self.0.clone(), name: name.to_owned(), tags } }
}

#[derive(Debug)]
struct OauthClient {
    api: http::Client,
    id: String,
    secret: SecretString,
}

#[async_trait]
impl Issuer for OauthClient {
    async fn issue(&self) -> Result<Grant, ProviderError> {
        #[derive(Deserialize)]
        struct TokenResponse {
            access_token: SecretString,
            expires_in: u64,
        }
        let fields = [("grant_type", "client_credentials"), ("client_id", self.id.as_str()), ("client_secret", self.secret.expose_secret())];
        let TokenResponse { access_token, expires_in } = self.api.query(self.api.request(Method::POST, ["oauth", "token"])?.form(&fields)).await?.decode()?;
        Grant::new(PROVIDER, "Bearer", access_token.expose_secret(), Some(Duration::from_secs(expires_in)))
    }
}

// --- [TAILNETS]

#[derive(Debug, Clone)]
pub struct Tailnet {
    api: http::Client,
    name: String,
    tags: BTreeSet<String>,
}

impl Tailnet {
    async fn devices(&self) -> Result<Vec<Device>, ProviderError> {
        #[derive(Deserialize)]
        struct Devices {
            devices: Vec<Device>,
        }
        self.api.get::<Devices>(["tailnet", &self.name, "devices"], EVERY_FIELD).await.map(|Devices { devices }| devices)
    }
}

#[async_trait]
impl Scope for Tailnet {
    fn provider(&self) -> Provider { PROVIDER }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.name.clone())) }
}

#[async_trait]
impl Natives<Device> for Tailnet {
    type Endpoint = ();

    fn rows(&self, (): (), _: Option<Lookup<'_>>) -> BoxStream<'_, Result<Device, ProviderError>> {
        self.devices().map_ok(|devices| stream::iter(devices.into_iter().map(Ok))).try_flatten_stream().boxed()
    }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<Device>, ProviderError> { present(self.api.get(["device", id], EVERY_FIELD).await) }

    async fn erase<T: Sync>(&self, (): (), found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { self.api.delete(["device", &found.identity.id]).await }
}

// --- [DEVICES]

#[serde_as]
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    node_id: String,
    #[serde(default)]
    name: String,
    hostname: String,
    addresses: BTreeSet<IpAddr>,
    #[serde(default)]
    user: String,
    tags: Option<BTreeSet<String>>,
    connected_to_control: Option<bool>,
    #[serde(default)]
    blocks_incoming_connections: bool,
    #[serde(default)]
    is_external: bool,
    authorized: Option<bool>,
    key_expiry_disabled: Option<bool>,
    #[serde(default)]
    #[serde_as(as = "NoneAsEmptyString")]
    expires: Option<Timestamp>,
    #[serde(default)]
    #[serde_as(as = "NoneAsEmptyString")]
    tailnet_lock_error: Option<String>,
    advertised_routes: Option<BTreeSet<IpNet>>,
    enabled_routes: Option<BTreeSet<IpNet>>,
}

impl Device {
    fn label(&self) -> &str { self.name.split_once('.').map_or(self.name.as_str(), |(label, _)| label) }
}

#[async_trait]
impl Kind<Tailnet> for Peer {
    type Native = Device;

    const ENDPOINT: () = ();
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    fn observe(_: &Tailnet, device: Device, (): &()) -> Result<Observation<Self>, ProviderError> {
        let owner = device.hostname.rsplit_once('-').and_then(|(_, request)| request.parse().ok()).map(Owner::Request);
        let name = Some(device.label()).filter(|label| !label.is_empty()).unwrap_or(&device.hostname).to_owned();
        let expires = device.expires.filter(|_| device.key_expiry_disabled != Some(true));
        let obstacles = [
            device.tailnet_lock_error,
            expires.is_some_and(|expires| expires <= Timestamp::now()).then(|| "device key expired".to_owned()),
            device.blocks_incoming_connections.then(|| "device blocks incoming connections".to_owned()),
            device.is_external.then(|| "shared device belongs to another tailnet".to_owned()),
        ];
        let peer = Self {
            addresses: device.addresses,
            groups: device.tags.unwrap_or_default(),
            connected: device.connected_to_control,
            approved: device.authorized == Some(true),
            expires,
            routes: (!device.is_external).then(|| Routes { advertised: device.advertised_routes.unwrap_or_default(), enabled: device.enabled_routes.unwrap_or_default() }),
        };
        Ok(peer.observed(device.node_id, name, owner, obstacles))
    }

    async fn apply(tailnet: &Tailnet, peer: &Observation<Self>, change: &<Self as Resource>::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let id = peer.identity.id.as_str();
        let (action, body) = match change {
            Change::Approval(approved) => ("authorized", json!({ "authorized": approved })),
            Change::Routes(edits) => ("routes", json!({ "routes": peer.observed.routed(edits).map_err(|reason| PROVIDER.refuse(id, reason))? })),
        };
        tailnet.api.submit(Method::POST, ["device", id, action], Some(&body)).await
    }
}
