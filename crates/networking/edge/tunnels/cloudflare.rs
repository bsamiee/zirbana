use core::cmp::Reverse;
use core::fmt;
use std::collections::BTreeMap;

use itertools::Itertools;
use reqwest::{Method, RequestBuilder, StatusCode};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{Status, Tunnel};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Tunnels {
    client: Client,
    account: Uuid,
}

impl Tunnels {
    #[must_use]
    pub const fn new(client: Client, account: Uuid) -> Self { Self { client, account } }

    pub async fn connect(client: Client) -> Result<Self, ProviderError> {
        #[derive(Deserialize)]
        struct Account {
            id: Uuid,
            name: String,
        }

        let accounts = client.list::<Account>(|page| Ok(client.request(Method::GET, ["accounts"])?.query(&[("page", page)]))).await?;
        match accounts.as_slice() {
            [account] => Ok(Self::new(client, account.id)),
            [] => Err(refused("the token", "it reaches no account")),
            accounts =>
                Err(refused(format_args!("a token reaching {}", accounts.iter().map(|account| format!("{} ({})", account.name, account.id.simple())).join(", ")), "a tunnel needs one account")),
        }
    }

    #[must_use]
    pub const fn account(&self) -> Uuid { self.account }

    pub async fn read(&self, id: Uuid) -> Result<Option<Tunnel>, ProviderError> {
        match self.client.read::<RemoteTunnel>(self.request(Method::GET, id, &[])?).await {
            Ok(found) if found.id == id && found.deleted_at.is_some() => Ok(None),
            Ok(found) => self.tunnel(&found, |found| found.id == id).map(Some),
            Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub async fn find(&self, name: &str) -> Result<Option<Tunnel>, ProviderError> {
        let account = self.account.simple().to_string();
        let found = self
            .client
            .list::<RemoteTunnel>(|page| Ok(self.client.request(Method::GET, ["accounts", &account, "cfd_tunnel"])?.query(&[("name", name), ("is_deleted", "false")]).query(&[("page", page)])))
            .await?;
        let mut exact = found.into_iter().filter(|tunnel| tunnel.name == name && tunnel.deleted_at.is_none());
        match (exact.next(), exact.next()) {
            (None, _) => Ok(None),
            (Some(tunnel), None) => self.tunnel(&tunnel, |_| true).map(Some),
            (Some(_), Some(_)) => Err(ProviderError::ambiguous(PROVIDER, format_args!("tunnel {name} in account {}", self.account))),
        }
    }

    pub async fn create(&self, name: &str) -> Result<Tunnel, ProviderError> {
        self.find(name).await?.is_none().ok_or_else(|| refused(name, "a tunnel of the account already uses the name"))?;
        let account = self.account.simple().to_string();
        let request = self.client.request(Method::POST, ["accounts", &account, "cfd_tunnel"])?.json(&Creation { name, config_src: Source::Cloudflare });
        let created = self.client.write::<RemoteTunnel>(request).await?;
        self.tunnel(&created, |tunnel| tunnel.name == name).map_err(ProviderError::unconfirmed)
    }

    pub async fn update(&self, id: Uuid, origins: &BTreeMap<String, Url>) -> Result<u64, ProviderError> {
        let ConfigurationVersion { version, config } = self.client.read(self.request(Method::GET, id, &["configurations"])?).await?;
        let current = config.unwrap_or_default();
        let desired = Configuration { ingress: routed(current.ingress.clone(), origins)?, settings: current.settings.clone() };
        if current == desired {
            return Ok(version);
        }
        let request = self.request(Method::PUT, id, &["configurations"])?.json(&serde_json::json!({ "config": desired }));
        let reply = self.client.write::<ConfigurationVersion>(request).await?;
        (reply.config == Some(desired))
            .then_some(reply.version)
            .ok_or_else(|| ProviderError::sdk(PROVIDER, "observe the Cloudflare Tunnel ingress")(format!("{id} did not report the applied ingress settings")).unconfirmed())
    }

    pub async fn delete(&self, id: Uuid) -> Result<(), ProviderError> {
        match self.client.write::<RemoteTunnel>(self.request(Method::DELETE, id, &[])?).await {
            Ok(found) if found.id == id && found.deleted_at.is_some() => Ok(()),
            Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(()),
            Ok(_) => Err(ProviderError::sdk(PROVIDER, "delete the tunnel")(format!("the answer did not confirm the removal of {id}")).unconfirmed()),
            Err(error) => Err(error),
        }
    }

    pub async fn token(&self, id: Uuid) -> Result<SecretString, ProviderError> { self.client.read::<String>(self.request(Method::GET, id, &["token"])?).await.map(SecretString::from) }

    fn request(&self, method: Method, id: Uuid, operation: &[&str]) -> Result<RequestBuilder, ProviderError> {
        let (account, tunnel) = (self.account.simple().to_string(), id.to_string());
        self.client.request(method, ["accounts", account.as_str(), "cfd_tunnel", tunnel.as_str()].into_iter().chain(operation.iter().copied()))
    }

    fn tunnel(&self, found: &RemoteTunnel, identifies: impl FnOnce(&RemoteTunnel) -> bool) -> Result<Tunnel, ProviderError> {
        let usable = identifies(found) && found.is_active();
        usable
            .then(|| Tunnel { id: found.id, name: found.name.clone(), status: found.status, hostname: format!("{}.cfargotunnel.com", found.id) })
            .ok_or_else(|| refused(format_args!("tunnel {} in account {}", found.name, self.account), "it is deleted, configured locally or another tunnel"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Source {
    Cloudflare,
    Local,
}

#[derive(Deserialize)]
struct RemoteTunnel {
    id: Uuid,
    name: String,
    config_src: Option<Source>,
    remote_config: Option<bool>,
    #[serde(default)]
    status: Status,
    deleted_at: Option<String>,
}

impl RemoteTunnel {
    fn is_active(&self) -> bool { self.deleted_at.is_none() && self.config_src.map_or(self.remote_config == Some(true), |source| source == Source::Cloudflare) }
}

#[derive(Serialize)]
struct Creation<'name> {
    name: &'name str,
    config_src: Source,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Configuration {
    #[serde(default)]
    ingress: Vec<Ingress>,
    #[serde(flatten)]
    settings: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Ingress {
    #[serde(skip_serializing_if = "Option::is_none")]
    hostname: Option<String>,
    service: String,
    #[serde(flatten)]
    options: Map<String, Value>,
}

#[derive(Deserialize)]
struct ConfigurationVersion {
    version: u64,
    #[serde(default)]
    config: Option<Configuration>,
}

impl Ingress {
    fn host(&self) -> Option<String> { self.hostname.as_deref().map(normalized) }

    fn matches_every_path(&self) -> bool { self.options.get("path").is_none_or(Value::is_null) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn routed(mut ingress: Vec<Ingress>, origins: &BTreeMap<String, Url>) -> Result<Vec<Ingress>, ProviderError> {
    let mut wanted = BTreeMap::new();
    for (host, origin) in origins {
        let service = origin.as_str().trim_end_matches('/').to_owned();
        let previous = wanted.insert(normalized(host), service.clone());
        previous.is_none_or(|held| held == service).ok_or_else(|| refused(host, "a hostname has one origin"))?;
    }
    let held = ingress.iter().filter(|route| route.matches_every_path()).filter_map(Ingress::host).counts();
    wanted.keys().find(|host| held.get(*host).is_some_and(|count| *count > 1)).map_or(Ok(()), |host| Err(refused(host, "the tunnel routes the hostname more than once")))?;
    for route in ingress.iter_mut().filter(|route| route.matches_every_path()) {
        if let Some(service) = route.host().and_then(|host| wanted.remove(&host)) {
            route.service = service;
        }
    }
    let insertion = ingress.iter().position(|route| route.hostname.as_deref().is_none_or(|name| name.starts_with("*."))).unwrap_or(ingress.len());
    let added = wanted.into_iter().sorted_by_key(|(host, _)| (host.starts_with("*."), Reverse(host.len())));
    ingress.splice(insertion..insertion, added.map(|(host, service)| Ingress { hostname: Some(host), service, options: Map::new() }));
    if ingress.last().is_none_or(|route| route.hostname.is_some() || !route.matches_every_path()) {
        ingress.push(Ingress { hostname: None, service: "http_status:404".to_owned(), options: Map::new() });
    }
    Ok(ingress)
}

fn normalized(host: &str) -> String { host.trim_end_matches('.').to_ascii_lowercase() }

fn refused(resource: impl fmt::Display, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }
