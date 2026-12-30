use core::{net::IpAddr, time::Duration};
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, stream};
use ipnet::IpNet;
use jiff::Timestamp;
use reqwest::Method;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::json;
use serde_with::{NoneAsEmptyString, serde_as};
use uuid::Uuid;
use zirbana_accounts::http::{Grant, Issuer};
use zirbana_accounts::{Discovery, Guarantees, Idempotency, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Resource, Scope, Supplier, http, present};

use crate::peers::{Change, Peer, Routes};

// --- [MODULES] -------------------------------------------------------------------------

mod enrollment;
mod policy;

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
        let api = http::Client::hosted(Provider::Tailscale, "https://api.tailscale.com/api/v2/")?;
        match credential {
            Credential::AccessToken(token) => api.authorized("Bearer", token).map(Self),
            Credential::OauthClient { id, secret } => Ok(Self(api.clone().issued(Arc::new(OauthClient { api, id: id.to_owned(), secret: secret.into() })))),
        }
    }

    #[must_use]
    pub fn tailnet(&self, name: &str) -> Tailnet { Tailnet { api: self.0.clone(), name: name.to_owned(), tags: BTreeSet::new() } }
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
        Grant::new(Provider::Tailscale, "Bearer", access_token.expose_secret(), Some(Duration::from_secs(expires_in)))
    }
}

// --- [DEVICES]

#[serde_as]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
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

    fn request(&self) -> Option<Uuid> { self.hostname.rsplit_once('-')?.1.parse().ok() }

    fn into_observation(self, now: Timestamp) -> Observation<Peer> {
        let owner = self.request().map(Owner::Request);
        let name = Some(self.label()).filter(|label| !label.is_empty()).unwrap_or(&self.hostname).to_owned();
        let peer = Peer {
            addresses: self.addresses,
            groups: self.tags.unwrap_or_default(),
            connected: self.connected_to_control,
            approved: self.authorized == Some(true),
            expires: self.expires.filter(|_| self.key_expiry_disabled != Some(true)),
            routes: (!self.is_external).then(|| Routes { advertised: self.advertised_routes.unwrap_or_default(), enabled: self.enabled_routes.unwrap_or_default() }),
        };
        let failure = self
            .tailnet_lock_error
            .or_else(|| peer.expires.is_some_and(|expires| expires <= now).then(|| "device key expired".to_owned()))
            .or_else(|| self.blocks_incoming_connections.then(|| "device blocks incoming connections".to_owned()));
        let failure = failure.or_else(|| self.is_external.then(|| "shared device belongs to another tailnet".to_owned()));
        peer.observe(self.node_id, name, owner, failure)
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
    #[must_use]
    pub fn tagged(self, tags: BTreeSet<String>) -> Self { Self { tags, ..self } }

    async fn devices(&self) -> Result<Vec<Device>, ProviderError> {
        #[derive(Deserialize)]
        struct Devices {
            devices: Vec<Device>,
        }
        self.api.get::<Devices>(["tailnet", &self.name, "devices"], &[("fields", "all")]).await.map(|Devices { devices }| devices)
    }
}

#[async_trait]
impl Scope for Tailnet {
    fn provider(&self) -> Provider { Provider::Tailscale }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.name.clone())) }
}

#[async_trait]
impl Supplier<Peer> for Tailnet {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Peer> {
        let observed = self.devices().map_ok(|devices| {
            let now = Timestamp::now();
            stream::iter(devices.into_iter().map(move |device| Ok(device.into_observation(now))))
        });
        observed.try_flatten_stream().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Peer>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => Ok(present(self.api.get::<Device>(["device", id], &[("fields", "all")]).await)?.map(|device| device.into_observation(Timestamp::now()))),
            Lookup::Owner(_) => lookup.select(self.provider(), self.list()).await,
        }
    }

    async fn apply(&self, peer: &Observation<Peer>, change: &<Peer as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &peer.identity.id;
        let (action, body) = match change {
            Change::Approval(approved) => ("authorized", json!({ "authorized": approved })),
            Change::Routes(edits) => {
                let routes = peer.observed.routes.as_ref().ok_or_else(|| ProviderError::incomplete(self.provider(), id))?;
                ("routes", json!({ "routes": routes.after(edits).map_err(|reason| self.provider().refuse(id, reason))? }))
            }
        };
        self.api.submit(Method::POST, ["device", id, action], Some(&body)).await.map(|()| None)
    }

    async fn delete(&self, peer: &Observation<Peer>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.api.delete(["device", &peer.identity.id]).await.map(|()| None) }
}
