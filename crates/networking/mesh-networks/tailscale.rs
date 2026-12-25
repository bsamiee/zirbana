use core::net::IpAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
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

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Tailscale;

const ALL_FIELDS: [(&str, &str); 1] = [("fields", "all")];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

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
            Credential::OauthClient { id, secret } => Ok(Self(api.clone().issued(Arc::new(Login { api, id: id.to_owned(), secret: secret.into() })))),
        }
    }

    #[must_use]
    pub fn tailnet(&self, name: &str) -> Tailnet { Tailnet { api: self.0.clone(), name: name.to_owned() } }
}

#[derive(Debug)]
struct Login {
    api: http::Client,
    id: String,
    secret: SecretString,
}

#[async_trait]
impl Issuer for Login {
    async fn issue(&self) -> Result<Grant, ProviderError> {
        #[derive(Deserialize)]
        struct Answer {
            access_token: SecretString,
            expires_in: u64,
        }
        let fields = [("grant_type", "client_credentials"), ("client_id", self.id.as_str()), ("client_secret", self.secret.expose_secret())];
        let Answer { access_token, expires_in } = self.api.query(self.api.request(Method::POST, ["oauth", "token"])?.form(&fields)).await?.decode()?;
        Grant::new(PROVIDER, "Bearer", access_token.expose_secret(), Some(Duration::from_secs(expires_in)))
    }
}

// --- [TAILNETS]

#[derive(Debug, Clone)]
pub struct Tailnet {
    api: http::Client,
    name: String,
}

impl Tailnet {
    fn observe(device: Device) -> Observation<Peer> {
        let Device { id, hostname, addresses, tags, connected_to_control, authorized, key_expiry_disabled, expires, tailnet_lock_error, advertised_routes, enabled_routes } = device;
        let peer = Peer {
            addresses,
            groups: tags.unwrap_or_default(),
            connected: connected_to_control,
            approved: authorized != Some(false),
            expires: expires.filter(|_| !key_expiry_disabled),
            routes: Some(Routes { advertised: advertised_routes.unwrap_or_default(), enabled: enabled_routes.unwrap_or_default() }),
        };
        let ready = peer.connected != Some(false) && peer.approved && tailnet_lock_error.is_none();
        Observation { name: Some(hostname), failure: tailnet_lock_error, ..Observation::new(&id, &id, None, ready, peer) }
    }
}

#[async_trait]
impl Scope for Tailnet {
    fn provider(&self) -> Provider { PROVIDER }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.name.clone())) }
}

#[async_trait]
impl Supplier<Peer> for Tailnet {
    fn list(&self) -> Discovery<'_, Peer> {
        #[derive(Deserialize)]
        struct Listing {
            devices: Vec<Device>,
        }
        let listed = stream::once(self.api.get::<Listing>(["tailnet", &self.name, "devices"], &ALL_FIELDS));
        listed.map_ok(|listing| stream::iter(listing.devices.into_iter().map(|device| Ok(Self::observe(device))))).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Peer>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return Ok(None) };
        Ok(present(self.api.get(["device", id], &ALL_FIELDS).await)?.map(Self::observe))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Peer>, change: &<Peer as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let held = found.observed.routes.iter().flat_map(|routes| &routes.enabled).map(|route| (*route, true));
        let stated = held.chain(change.iter().map(|(route, enabled)| (route.trunc(), *enabled))).collect::<BTreeMap<_, _>>();
        let body = json!({ "routes": stated.into_iter().filter_map(|(route, enabled)| enabled.then_some(route)).collect::<Vec<_>>() });
        self.api.submit(Method::POST, ["device", &found.identity.id, "routes"], Some(&body)).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Peer>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.api.delete(["device", &found.identity.id]).await.map(|()| None) }
}

#[async_trait]
impl Peers for Tailnet {
    async fn enrollment_keys(&self) -> Result<Vec<EnrollmentKey>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            keys: Vec<Key>,
        }
        #[derive(Deserialize)]
        #[serde(tag = "keyType", rename_all = "lowercase")]
        enum Key {
            Auth {
                id: String,
                #[serde(default)]
                description: String,
                expires: Timestamp,
                #[serde(default)]
                invalid: bool,
            },
            #[serde(other)]
            Other,
        }
        let listing = self.api.get::<Listing>(["tailnet", &self.name, "keys"], &[("all", "true")]).await?;
        let auth = listing.keys.into_iter().filter_map(|key| match key {
            Key::Auth { id, description, expires, invalid } => Some(EnrollmentKey { id, name: description, expires: Some(expires), usable: !invalid }),
            Key::Other => None,
        });
        Ok(auth.collect())
    }

    async fn issue_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<IssuedKey, ProviderError> {
        let device = json!({ "ephemeral": spec.ephemeral, "preauthorized": true, "reusable": false, "tags": spec.groups });
        let body = json!({ "description": spec.name(), "expirySeconds": spec.seconds(PROVIDER)?, "capabilities": { "devices": { "create": device } } });
        self.api.write(Method::POST, ["tailnet", &self.name, "keys"], &body).await
    }

    async fn revoke_key(&self, id: &str) -> Result<(), ProviderError> { self.api.delete(["tailnet", &self.name, "keys", id]).await }
}

#[serde_as]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    #[serde(rename = "nodeId")]
    id: String,
    hostname: String,
    addresses: BTreeSet<IpAddr>,
    tags: Option<BTreeSet<String>>,
    connected_to_control: Option<bool>,
    authorized: Option<bool>,
    #[serde(default)]
    key_expiry_disabled: bool,
    #[serde(default)]
    #[serde_as(as = "NoneAsEmptyString")]
    expires: Option<Timestamp>,
    #[serde(default)]
    #[serde_as(as = "NoneAsEmptyString")]
    tailnet_lock_error: Option<String>,
    advertised_routes: Option<BTreeSet<IpNet>>,
    enabled_routes: Option<BTreeSet<IpNet>>,
}
