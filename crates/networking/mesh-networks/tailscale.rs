use core::{net::IpAddr, ops::RangeInclusive, time::Duration};
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream};
use ipnet::IpNet;
use jiff::Timestamp;
use reqwest::Method;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::json;
use serde_with::{NoneAsEmptyString, serde_as};
use uuid::Uuid;
use zirbana_accounts::http::{Grant, Issuer};
use zirbana_accounts::{CONCURRENT_READS, Discovery, Lookup, Observation, Operation, Provider, ProviderError, Refusal, Resource, Scope, Supplier, http, present};

use crate::peers::{Change, EnrollmentKey, EnrollmentKeySpec, IssuedKey, Peer, Peers, Routes};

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
    pub fn tailnet(&self, name: &str) -> Tailnet { Tailnet { api: self.0.clone(), name: name.to_owned() } }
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
    hostname: String,
    addresses: BTreeSet<IpAddr>,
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
    fn into_observation(self, now: Timestamp) -> Observation<Peer> {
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
        peer.observe(self.node_id, self.hostname, failure)
    }
}

// --- [TAILNETS]

#[derive(Debug, Clone)]
pub struct Tailnet {
    api: http::Client,
    name: String,
}

#[async_trait]
impl Scope for Tailnet {
    fn provider(&self) -> Provider { Provider::Tailscale }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.name.clone())) }
}

#[async_trait]
impl Supplier<Peer> for Tailnet {
    fn list(&self) -> Discovery<'_, Peer> {
        #[derive(Deserialize)]
        struct Devices {
            devices: Vec<Device>,
        }
        let devices = self.api.get::<Devices>(["tailnet", &self.name, "devices"], &[("fields", "all")]);
        devices
            .map_ok(|Devices { devices }| {
                let now = Timestamp::now();
                stream::iter(devices.into_iter().map(move |device| Ok(device.into_observation(now))))
            })
            .try_flatten_stream()
            .boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Peer>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => Ok(present(self.api.get::<Device>(["device", id], &[("fields", "all")]).await)?.map(|device| device.into_observation(Timestamp::now()))),
            Lookup::Owner(_) => Ok(None),
        }
    }

    fn marks(&self) -> bool { false }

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

#[async_trait]
impl Peers for Tailnet {
    async fn enrollment_keys(&self) -> Result<Vec<EnrollmentKey>, ProviderError> {
        #[derive(Deserialize)]
        struct Keys {
            keys: Vec<KeyId>,
        }
        #[derive(Deserialize)]
        struct KeyId {
            id: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct KeyDetails {
            id: String,
            key_type: String,
            #[serde(default)]
            description: String,
            expires: Option<Timestamp>,
            #[serde(default)]
            invalid: bool,
        }
        let Keys { keys } = self.api.get(["tailnet", &self.name, "keys"], &[("all", "true")]).await?;
        let details = keys.iter().map(|key| self.api.find::<KeyDetails>(["tailnet", &self.name, "keys", &key.id])).collect::<Vec<_>>();
        let keys = stream::iter(details).buffered(CONCURRENT_READS).try_collect::<Vec<_>>().await?;
        let now = Timestamp::now();
        let auth = keys.into_iter().flatten().filter(|key| key.key_type == "auth");
        Ok(auth.map(|KeyDetails { id, description, expires, invalid, .. }| EnrollmentKey { id, name: description, expires, usable: !invalid && expires.is_none_or(|expiry| expiry > now) }).collect())
    }

    fn key_lifetimes(&self) -> RangeInclusive<Duration> { Duration::from_secs(1)..=Duration::from_hours(90 * 24) }

    fn key_description(&self, description: &str) -> Result<(), Refusal> {
        let allowed = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b' ');
        (description.len() <= 50 && description.bytes().all(allowed)).ok_or(Refusal::Invalid("use at most 50 letters, digits, spaces or hyphens including the request ID"))
    }

    async fn issue_key(&self, spec: &EnrollmentKeySpec<'_>, description: &str) -> Result<IssuedKey, ProviderError> {
        let device = json!({ "ephemeral": spec.ephemeral, "preauthorized": true, "reusable": false, "tags": spec.groups });
        let body = json!({ "description": description, "expirySeconds": spec.lifetime.as_secs(), "capabilities": { "devices": { "create": device } } });
        self.api.write(Method::POST, ["tailnet", &self.name, "keys"], &body).await
    }

    async fn revoke_key(&self, id: &str) -> Result<(), ProviderError> { self.api.delete(["tailnet", &self.name, "keys", id]).await }
}
