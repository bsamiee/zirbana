use core::net::IpAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use jiff::Timestamp;
use reqwest::{Method, RequestBuilder, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use serde_with::{NoneAsEmptyString, serde_as};
use tokio::sync::Mutex;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Provider, ProviderError, Refusal, Resource, Scope, Supplier, http, present};
use zirbana_accounts::http::Response;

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
            Credential::AccessToken(token) => api.authorized("Bearer", token).map(|authorized| Self { api: authorized, oauth: None }),
            Credential::OauthClient { id, secret } => Ok(Self { api, oauth: Some(Arc::new(OauthClient { id: id.to_owned(), secret: secret.into(), grant: Mutex::default() })) }),
        }
    }

    #[must_use]
    pub fn tailnet(&self, name: &str) -> Tailnet { Tailnet { client: self.clone(), name: name.to_owned() } }

    async fn send(&self, request: impl Fn(&http::Client) -> Result<RequestBuilder, ProviderError>) -> Result<Response, ProviderError> {
        let Some(oauth) = &self.oauth else { return self.api.send(request(&self.api)?).await };
        let granted = oauth.granted(&self.api, None).await?;
        match granted.send(request(&granted)?).await? {
            Response { status: StatusCode::UNAUTHORIZED, .. } => {
                let renewed = oauth.granted(&self.api, Some(&granted)).await?;
                renewed.send(request(&renewed)?).await
            }
            answer => Ok(answer),
        }
    }

    async fn get<T: DeserializeOwned>(&self, path: &[&str], query: &[(&str, &str)]) -> Result<Option<T>, ProviderError> {
        present(self.send(|api| Ok(api.request(Method::GET, path.iter().copied())?.query(query))).await?.decode())
    }

    async fn post(&self, path: &[&str], body: &Value) -> Result<Response, ProviderError> {
        self.send(|api| Ok(api.request(Method::POST, path.iter().copied())?.json(body))).await.and_then(Response::accepted).map_err(ProviderError::mutation)
    }

    async fn delete(&self, path: &[&str]) -> Result<(), ProviderError> {
        let answer = self.send(|api| api.request(Method::DELETE, path.iter().copied())).await.map_err(ProviderError::mutation)?;
        present(answer.accepted().map_err(ProviderError::mutation)).map(drop)
    }
}

impl OauthClient {
    async fn granted(&self, api: &http::Client, refused: Option<&Arc<http::Client>>) -> Result<Arc<http::Client>, ProviderError> {
        #[derive(Deserialize)]
        struct Answer {
            access_token: SecretString,
            expires_in: u64,
        }

        let mut held = self.grant.lock().await;
        let now = Instant::now();
        if let Some((_, client)) = held.as_ref().filter(|(until, client)| now < *until && refused.is_none_or(|old| !Arc::ptr_eq(old, client))) {
            return Ok(Arc::clone(client));
        }
        let fields = [("grant_type", "client_credentials"), ("client_id", self.id.as_str()), ("client_secret", self.secret.expose_secret())];
        let Answer { access_token, expires_in } = api.query(api.request(Method::POST, ["oauth", "token"])?.form(&fields)).await?.decode()?;
        let client = Arc::new(api.clone().authorized("Bearer", access_token.expose_secret())?);
        *held = now.checked_add(Duration::from_secs(expires_in) / 10 * 9).map(|until| (until, Arc::clone(&client)));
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
        let listed = stream::once(async move { self.client.get::<Listing>(&["tailnet", &self.name, "devices"], &ALL_FIELDS).await?.ok_or_else(|| PROVIDER.refuse(&self.name, Refusal::Absent)) });
        listed.map_ok(|listing| stream::iter(listing.devices.into_iter().map(|device| Ok(Self::observe(device))))).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Peer>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return Ok(None) };
        Ok(self.client.get(&["device", id], &ALL_FIELDS).await?.map(Self::observe))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Peer>, change: &<Peer as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let held = found.observed.routes.iter().flat_map(|routes| &routes.enabled).map(|route| (*route, true));
        let stated = held.chain(change.iter().map(|(route, enabled)| (route.trunc(), *enabled))).collect::<BTreeMap<_, _>>();
        let body = json!({ "routes": stated.into_iter().filter_map(|(route, enabled)| enabled.then_some(route)).collect::<Vec<_>>() });
        self.client.post(&["device", &found.identity.id, "routes"], &body).await.map(|_| None)
    }

    async fn delete(&self, found: &Observation<Peer>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.delete(&["device", &found.identity.id]).await.map(|()| None)
    }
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
        let listing = self.client.get::<Listing>(&["tailnet", &self.name, "keys"], &[("all", "true")]).await?.ok_or_else(|| PROVIDER.refuse(&self.name, Refusal::Absent))?;
        let auth = listing.keys.into_iter().filter_map(|key| match key {
            Key::Auth { id, description, expires, invalid } => Some(EnrollmentKey { id, name: description, expires: Some(expires), usable: !invalid }),
            Key::Other => None,
        });
        Ok(auth.collect())
    }

    async fn issue_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<IssuedKey, ProviderError> {
        let device = json!({ "ephemeral": spec.ephemeral, "preauthorized": true, "reusable": false, "tags": spec.groups });
        let body = json!({ "description": spec.name(), "expirySeconds": spec.seconds(PROVIDER)?, "capabilities": { "devices": { "create": device } } });
        self.client.post(&["tailnet", &self.name, "keys"], &body).await?.decode().map_err(ProviderError::mutation)
    }

    async fn revoke_key(&self, id: &str) -> Result<(), ProviderError> { self.client.delete(&["tailnet", &self.name, "keys", id]).await }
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
