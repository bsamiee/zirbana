use core::cmp::Reverse;
use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use reqwest::{Method, RequestBuilder, StatusCode};
use secrecy::SecretString;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_accounts::cloudflare::Client;

use super::PROVIDER;
use crate::{Status, Tunnel};

// --- [VALUES] --------------------------------------------------------------------------

const MANAGED: &str = "cloudflare";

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

        let accounts = client.list::<Account>(|| client.request(Method::GET, ["accounts"])).await?;
        match accounts.as_slice() {
            [account] => Ok(Self::new(client, account.id)),
            [] => Err(refused("the token", "it reaches no account")),
            accounts =>
                Err(refused(format_args!("a token reaching {}", accounts.iter().map(|account| format!("{} ({})", account.name, account.id.simple())).join(", ")), "a tunnel needs one account")),
        }
    }

    #[must_use]
    pub const fn account(&self) -> Uuid { self.account }

    pub async fn read(&self, id: Uuid) -> Result<Option<Tunnel<Uuid>>, ProviderError> {
        match self.client.read::<Native>(self.request(Method::GET, id, &[])?).await {
            Ok(found) if found.id != id => Err(refused(id, "the service returned another tunnel")),
            Ok(found) if found.deleted_at.is_some() => Ok(None),
            Ok(found) => self.tunnel(found).map(Some),
            Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub async fn find(&self, name: &str) -> Result<Option<Tunnel<Uuid>>, ProviderError> {
        let account = self.account.simple().to_string();
        let request = || Ok(self.client.request(Method::GET, ["accounts", &account, "cfd_tunnel"])?.query(&[("name", name), ("is_deleted", "false")]));
        let found = self.client.list::<Native>(request).await?.into_iter().filter(|tunnel| tunnel.name == name && tunnel.deleted_at.is_none());
        let tunnel = found.at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, format_args!("tunnel {name} in account {}", self.account)))?;
        tunnel.map(|tunnel| self.tunnel(tunnel)).transpose()
    }

    pub async fn create(&self, name: &str) -> Result<Tunnel<Uuid>, ProviderError> {
        self.find(name).await?.is_none().ok_or_else(|| refused(name, "a tunnel of the account already uses the name"))?;
        let account = self.account.simple().to_string();
        let request = self.client.request(Method::POST, ["accounts", &account, "cfd_tunnel"])?.json(&json!({ "name": name, "config_src": MANAGED }));
        let created = self.client.write::<Native>(request).await?;
        (created.name == name && created.deleted_at.is_none()).ok_or_else(|| refused(name, "the creation response identifies another tunnel").unconfirmed())?;
        self.tunnel(created).map_err(ProviderError::unconfirmed)
    }

    pub async fn update(&self, id: Uuid, origins: &BTreeMap<String, Url>) -> Result<u64, ProviderError> { self.configure(id, |ingress| routed(ingress, origins)).await }

    pub async fn withdraw(&self, id: Uuid, hosts: &BTreeSet<String>) -> Result<u64, ProviderError> {
        let withdrawn = hosts.iter().map(|host| normalized(host)).collect::<BTreeSet<_>>();
        self.configure(id, |mut ingress| {
            ingress.retain(|route| !(route.matches_every_path() && route.host().is_some_and(|host| withdrawn.contains(&host))));
            Ok(ingress)
        })
        .await
    }

    async fn configure(&self, id: Uuid, change: impl FnOnce(Vec<Ingress>) -> Result<Vec<Ingress>, ProviderError>) -> Result<u64, ProviderError> {
        let ConfigurationVersion { version, config } = self.client.read(self.request(Method::GET, id, &["configurations"])?).await?;
        let current = config.unwrap_or_default();
        let desired = Configuration { ingress: change(current.ingress.clone())?, settings: current.settings.clone() };
        if current == desired {
            return Ok(version);
        }
        let request = self.request(Method::PUT, id, &["configurations"])?.json(&json!({ "config": desired }));
        self.client.write::<ConfigurationVersion>(request).await.map(|applied| applied.version)
    }

    pub async fn delete(&self, id: Uuid) -> Result<(), ProviderError> {
        match self.client.write::<IgnoredAny>(self.request(Method::DELETE, id, &[])?).await {
            Err(error) if error.status() != Some(StatusCode::NOT_FOUND) => Err(error),
            _ => Ok(()),
        }
    }

    pub async fn token(&self, id: Uuid) -> Result<SecretString, ProviderError> { self.client.read::<String>(self.request(Method::GET, id, &["token"])?).await.map(SecretString::from) }

    fn request(&self, method: Method, id: Uuid, operation: &[&str]) -> Result<RequestBuilder, ProviderError> {
        let (account, tunnel) = (self.account.simple().to_string(), id.to_string());
        self.client.request(method, ["accounts", account.as_str(), "cfd_tunnel", tunnel.as_str()].into_iter().chain(operation.iter().copied()))
    }

    fn tunnel(&self, Native { id, name, config_src, remote_config, status, .. }: Native) -> Result<Tunnel<Uuid>, ProviderError> {
        let is_managed = config_src.map_or(remote_config == Some(true), |source| source == MANAGED);
        is_managed.ok_or_else(|| refused(format_args!("tunnel {name} in account {}", self.account), "it is configured where its connector runs"))?;
        Ok(Tunnel { id, name, status, hostname: format!("{id}.cfargotunnel.com") })
    }
}

#[derive(Deserialize)]
struct Native {
    id: Uuid,
    name: String,
    config_src: Option<String>,
    remote_config: Option<bool>,
    #[serde(default)]
    status: Status,
    deleted_at: Option<String>,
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
