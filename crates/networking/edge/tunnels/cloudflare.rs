use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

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
            (Some(_), Some(_)) => Err(ProviderError::Ambiguous { provider: PROVIDER, resource: format!("tunnel {name} in account {}", self.account) }),
        }
    }

    pub async fn create(&self, name: &str) -> Result<Tunnel, ProviderError> {
        self.find(name).await?.is_none().ok_or_else(|| ProviderError::Configuration { provider: PROVIDER, resource: name.to_owned(), reason: "a tunnel of the account already uses the name" })?;
        let account = self.account.simple().to_string();
        let request = self.client.request(Method::POST, ["accounts", &account, "cfd_tunnel"])?.json(&Creation { name, config_src: Source::Cloudflare });
        let created = self.client.write::<RemoteTunnel>(request).await?;
        self.tunnel(&created, |tunnel| tunnel.name == name).map_err(ProviderError::unconfirmed)
    }

    pub async fn update(&self, id: Uuid, origins: &BTreeMap<String, Url>) -> Result<u64, ProviderError> {
        let current = self.client.read::<ConfigurationVersion>(self.request(Method::GET, id, &["configurations"])?).await?;
        let current_config = current.config.unwrap_or_default();
        let mut added = BTreeMap::<String, String>::new();
        for (host, origin) in origins {
            let key = host.trim_end_matches('.').to_ascii_lowercase();
            let value = origin.as_str().trim_end_matches('/').to_owned();
            match added.entry(key) {
                Entry::Vacant(slot) => {
                    slot.insert(value);
                }
                Entry::Occupied(existing) if *existing.get() == value => {}
                Entry::Occupied(existing) => return Err(ProviderError::sdk(PROVIDER, "change the Cloudflare Tunnel ingress")(format!("several origins target {}", existing.key()))),
            }
        }
        let mut replaced = BTreeSet::new();
        let mut ingress = current_config.ingress.clone();
        for route in &mut ingress {
            let Some(hostname) = route.hostname.as_deref().map(|name| name.trim_end_matches('.').to_ascii_lowercase()).filter(|_| route.options.get("path").is_none_or(Value::is_null)) else {
                continue;
            };
            match (added.remove(&hostname), replaced.contains(&hostname)) {
                (Some(service), _) => {
                    route.service = service;
                    replaced.insert(hostname);
                }
                (None, true) => return Err(ProviderError::sdk(PROVIDER, "change the Cloudflare Tunnel ingress")(format!("several unqualified routes match {hostname}"))),
                (None, false) => {}
            }
        }
        let insertion = ingress.iter().position(|route| route.hostname.as_deref().is_none_or(|name| name.starts_with("*."))).unwrap_or(ingress.len());
        let mut routes = added.into_iter().collect::<Vec<_>>();
        routes.sort_by(|(left, _), (right, _)| (left.starts_with("*."), core::cmp::Reverse(left.len()), left).cmp(&(right.starts_with("*."), core::cmp::Reverse(right.len()), right)));
        ingress.splice(insertion..insertion, routes.into_iter().map(|(hostname, service)| Ingress { hostname: Some(hostname), service, options: Map::new() }));
        if ingress.last().is_none_or(|route| route.hostname.is_some() || route.options.get("path").is_some_and(|path| !path.is_null())) {
            ingress.push(Ingress { hostname: None, service: "http_status:404".to_owned(), options: Map::new() });
        }
        let desired = Configuration { ingress, settings: current_config.settings.clone() };
        if current_config == desired {
            Ok(current.version)
        } else {
            #[derive(Serialize)]
            struct Update {
                config: Configuration,
            }

            let update = Update { config: desired };
            let reply = self.client.write::<ConfigurationVersion>(self.request(Method::PUT, id, &["configurations"])?.json(&update)).await?;
            (reply.config.as_ref() == Some(&update.config))
                .then_some(reply.version)
                .ok_or_else(|| ProviderError::sdk(PROVIDER, "observe the Cloudflare Tunnel ingress")(format!("{id} did not report the applied ingress settings")).unconfirmed())
        }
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
        usable.then(|| Tunnel { id: found.id, name: found.name.clone(), status: found.status, hostname: format!("{}.cfargotunnel.com", found.id) }).ok_or_else(|| ProviderError::Configuration {
            provider: PROVIDER,
            resource: format!("tunnel {} in account {}", found.name, self.account),
            reason: "it is deleted, configured locally or another tunnel",
        })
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
