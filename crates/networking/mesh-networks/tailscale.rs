use core::{net::IpAddr, num::NonZero, time::Duration};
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
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Provider, ProviderError, Resource, Scope, Supplier, http, present};

use crate::peers::{EnrollmentKey, EnrollmentKeySpec, IssuedKey, Peer, Peers, Routes};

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
    fn into_observation(self) -> Observation<Peer> {
        let peer = Peer {
            addresses: self.addresses,
            groups: self.tags.unwrap_or_default(),
            connected: self.connected_to_control,
            approved: self.authorized != Some(false),
            expires: self.expires.filter(|_| self.key_expiry_disabled != Some(true)),
            routes: Some(Routes { advertised: self.advertised_routes.unwrap_or_default(), enabled: self.enabled_routes.unwrap_or_default() }),
        };
        let ready = peer.connected != Some(false) && peer.approved && self.tailnet_lock_error.is_none();
        Observation { name: Some(self.hostname), failure: self.tailnet_lock_error, ..Observation::new(self.node_id.clone(), self.node_id, None, ready, peer) }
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
        devices.map_ok(|Devices { devices }| stream::iter(devices.into_iter().map(|device| Ok(device.into_observation())))).try_flatten_stream().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Peer>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => Ok(present(self.api.get(["device", id], &[("fields", "all")]).await)?.map(Device::into_observation)),
            Lookup::Owner(_) => Ok(None),
        }
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Peer>, change: &<Peer as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let body = json!({ "routes": found.observed.routes.as_ref().map(|routes| routes.after(change)) });
        self.api.submit(Method::POST, ["device", &found.identity.id, "routes"], Some(&body)).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Peer>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.api.delete(["device", &found.identity.id]).await.map(|()| None) }
}

#[async_trait]
impl Peers for Tailnet {
    async fn enrollment_keys(&self) -> Result<Vec<EnrollmentKey>, ProviderError> {
        #[derive(Deserialize)]
        struct Keys {
            keys: Vec<KeyDetails>,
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
        let auth = keys.into_iter().filter(|key| key.key_type == "auth");
        Ok(auth.map(|KeyDetails { id, description, expires, invalid, .. }| EnrollmentKey { id, name: description, expires, usable: !invalid }).collect())
    }

    async fn issue_key(&self, spec: &EnrollmentKeySpec<'_>, seconds: NonZero<u64>) -> Result<IssuedKey, ProviderError> {
        let device = json!({ "ephemeral": spec.ephemeral, "preauthorized": true, "reusable": false, "tags": spec.groups });
        let body = json!({ "description": spec.name(), "expirySeconds": seconds, "capabilities": { "devices": { "create": device } } });
        self.api.write(Method::POST, ["tailnet", &self.name, "keys"], &body).await
    }

    async fn revoke_key(&self, id: &str) -> Result<(), ProviderError> { self.api.delete(["tailnet", &self.name, "keys", id]).await }
}
