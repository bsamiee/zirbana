use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use hickory_resolver::proto::rr::rdata::CNAME;
use reqwest::{Method, RequestBuilder, StatusCode, Url};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;
use zirbana_document::provider::cloudflare;

use crate::account::Accounts;
use crate::dns::cloudflare::{answer, endpoint, list};
use crate::dns::records::failed;
use crate::dns::{Authority, Name, Observation, RData, RecordSet, Ttl, absolute};
use crate::error::VendorsError;
use crate::http::client;

// --- [TUNNELS] -------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelStatus {
    Inactive,
    Down,
    Degraded,
    Healthy,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunnelIntent {
    Create,
    Resume,
    Use(Uuid),
}

#[derive(Debug, Clone, Serialize)]
pub struct Tunnel {
    pub id: Uuid,
    pub status: TunnelStatus,
    account: Uuid,
}

impl Tunnel {
    pub fn record(&self, host: Name) -> Result<RecordSet, VendorsError> {
        let destination = absolute(&format!("{}.cfargotunnel.com", self.id)).map_err(|source| failed("address a Cloudflare Tunnel", source))?;
        RecordSet::new(host, Ttl::Automatic, [RData::CNAME(CNAME(destination))])?.proxied()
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
    status: TunnelStatus,
    deleted_at: Option<String>,
}

impl RemoteTunnel {
    fn active(&self) -> bool { self.deleted_at.is_none() && self.config_src.map_or(self.remote_config == Some(true), |source| source == Source::Cloudflare) }
}

#[derive(Serialize)]
struct TunnelCreation<'zone> {
    name: &'zone str,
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

// --- [CACHE_RULES] ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cache {
    RespectOrigin,
    Retire,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheReceipt {
    pub ruleset: String,
    pub rule: String,
    pub version: String,
}

#[derive(Deserialize)]
struct Ruleset {
    id: String,
    version: String,
    #[serde(default)]
    rules: Vec<Rule>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Rule {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    description: Option<String>,
    expression: String,
    action: String,
    #[serde(default)]
    action_parameters: Value,
    enabled: bool,
}

impl Rule {
    fn cached(host: &Name, owner: &str) -> Result<Self, VendorsError> {
        let domain = host.to_ascii().to_ascii_lowercase();
        let hostname = domain.trim_end_matches('.');
        let quoted = serde_json::to_string(hostname).map_err(|source| failed("quote a cache rule host", source))?;
        Ok(Self {
            id: None,
            reference: Some(hostname.to_owned()),
            description: Some(owner.to_owned()),
            expression: format!("http.host eq {quoted}"),
            action: "set_cache_settings".to_owned(),
            action_parameters: serde_json::json!({
                "cache": true,
                "edge_ttl": { "mode": "bypass_by_default" },
                "browser_ttl": { "mode": "respect_origin" },
                "vary": { "default": { "action": "passthrough" } }
            }),
            enabled: true,
        })
    }
}

// --- [CLIENT] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    token: SecretString,
    account: Uuid,
    zone: String,
}

impl Client {
    pub fn connect(authority: &Observation, accounts: &Accounts) -> Result<Self, VendorsError> {
        let Authority::Cloudflare { account, zone, .. } = &authority.authority else { return Err(VendorsError::AuthorityChanged) };
        let account = account.parse().map_err(|error| failed("decode the Cloudflare account ID", error))?;
        let token = accounts.token(cloudflare::CREDENTIAL, &authority.domain)?;
        Ok(Self { http: client()?, token: SecretString::from(token.to_owned()), account, zone: zone.clone() })
    }

    #[must_use]
    pub const fn account(&self) -> Uuid { self.account }

    pub async fn tunnel(&self, name: &str, intent: TunnelIntent) -> Result<Tunnel, VendorsError> {
        let account = self.account.simple().to_string();
        if let TunnelIntent::Use(id) = intent {
            let found = answer::<RemoteTunnel>(self.request(Method::GET, &["accounts", &account, "cfd_tunnel", &id.to_string()])?).await?.0;
            return self.owned(&found, |tunnel| tunnel.id == id && tunnel.name == name);
        }
        match (self.find(name).await?, intent) {
            (Some(tunnel), TunnelIntent::Resume) => Ok(tunnel),
            (None, _) => {
                let request = self.request(Method::POST, &["accounts", &account, "cfd_tunnel"])?.json(&TunnelCreation { name, config_src: Source::Cloudflare });
                let (created, _) = answer::<RemoteTunnel>(request).await.map_err(VendorsError::mutation)?;
                self.owned(&created, |tunnel| tunnel.name == name).map_err(VendorsError::unconfirmed)
            }
            _ => Err(failed("acquire a Cloudflare Tunnel", format!("a tunnel already uses the name {name} in account {}", self.account))),
        }
    }

    pub async fn find(&self, name: &str) -> Result<Option<Tunnel>, VendorsError> {
        let endpoint = endpoint(&["accounts", &self.account.simple().to_string(), "cfd_tunnel"])?;
        let found =
            list::<RemoteTunnel>(|page| self.http.get(endpoint.clone()).bearer_auth(self.token.expose_secret()).query(&[("name", name), ("is_deleted", "false")]).query(&[("page", page)])).await?;
        let mut exact = found.into_iter().filter(|tunnel| tunnel.name == name && tunnel.deleted_at.is_none());
        match (exact.next(), exact.next()) {
            (None, None) => Ok(None),
            (Some(tunnel), None) => self.owned(&tunnel, |_| true).map(Some),
            _ => Err(failed("observe a Cloudflare Tunnel", format!("several tunnels use the name {name} in account {}", self.account))),
        }
    }

    pub async fn observe(&self, tunnel: &Tunnel) -> Result<Tunnel, VendorsError> {
        let found = answer::<RemoteTunnel>(self.tunnel_request(Method::GET, tunnel, &[])?).await?.0;
        self.owned(&found, |found| found.id == tunnel.id)
    }

    pub async fn retire(&self, tunnel: &Tunnel) -> Result<(), VendorsError> {
        match answer::<RemoteTunnel>(self.tunnel_request(Method::DELETE, tunnel, &[])?).await {
            Ok((found, _)) if found.id == tunnel.id && found.deleted_at.is_some() => Ok(()),
            Err(VendorsError::Answered { status: StatusCode::NOT_FOUND, .. }) => Ok(()),
            Ok(_) => Err(VendorsError::AuthorityChanged.unconfirmed()),
            Err(source) => Err(source.mutation()),
        }
    }

    pub async fn token(&self, tunnel: &Tunnel) -> Result<SecretString, VendorsError> {
        let request = self.tunnel_request(Method::GET, tunnel, &["token"])?;
        answer::<String>(request).await.map(|(token, _)| token.into())
    }

    pub async fn configure(&self, tunnel: &Tunnel, origins: &BTreeMap<Name, Url>) -> Result<u64, VendorsError> {
        let current = answer::<ConfigurationVersion>(self.tunnel_request(Method::GET, tunnel, &["configurations"])?).await?.0;
        let current_config = current.config.unwrap_or_default();
        let mut wanted = BTreeMap::<String, String>::new();
        for (host, origin) in origins {
            let key = host.to_ascii().trim_end_matches('.').to_ascii_lowercase();
            let value = origin.as_str().trim_end_matches('/').to_owned();
            match wanted.entry(key) {
                Entry::Vacant(slot) => {
                    slot.insert(value);
                }
                Entry::Occupied(existing) if *existing.get() == value => {}
                Entry::Occupied(existing) => return Err(failed("change the Cloudflare Tunnel ingress", format!("several origins target {}", existing.key()))),
            }
        }
        let mut replaced = BTreeSet::new();
        let mut ingress = current_config.ingress.clone();
        for route in &mut ingress {
            let Some(hostname) = route.hostname.as_deref().map(|name| name.trim_end_matches('.').to_ascii_lowercase()).filter(|_| route.options.get("path").is_none_or(Value::is_null)) else {
                continue;
            };
            match (wanted.remove(&hostname), replaced.contains(&hostname)) {
                (Some(service), _) => {
                    route.service = service;
                    replaced.insert(hostname);
                }
                (None, true) => return Err(failed("change the Cloudflare Tunnel ingress", format!("several unqualified routes match {hostname}"))),
                (None, false) => {}
            }
        }
        let insertion = ingress.iter().position(|route| route.hostname.as_deref().is_none_or(|name| name.starts_with("*."))).unwrap_or(ingress.len());
        let mut added = wanted.into_iter().collect::<Vec<_>>();
        added.sort_by(|(left, _), (right, _)| (left.starts_with("*."), core::cmp::Reverse(left.len()), left).cmp(&(right.starts_with("*."), core::cmp::Reverse(right.len()), right)));
        ingress.splice(insertion..insertion, added.into_iter().map(|(hostname, service)| Ingress { hostname: Some(hostname), service, options: Map::new() }));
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
            let request = self.tunnel_request(Method::PUT, tunnel, &["configurations"])?.json(&update);
            let (reply, _) = answer::<ConfigurationVersion>(request).await.map_err(VendorsError::mutation)?;
            (reply.config.as_ref() == Some(&update.config))
                .then_some(reply.version)
                .ok_or_else(|| failed("observe the Cloudflare Tunnel ingress", format!("{} did not report the applied ingress settings", tunnel.id)).unconfirmed())
        }
    }

    pub async fn cache(&self, host: &Name, owner: &str, wanted: Cache) -> Result<Option<CacheReceipt>, VendorsError> {
        let desired = Rule::cached(host, owner)?;
        let state = match (self.ruleset().await?, wanted) {
            (Some(state), _) => state,
            (None, Cache::Retire) => return Ok(None),
            (None, Cache::RespectOrigin) => self.create_ruleset().await?,
        };
        let matching = |rule: &Rule| {
            rule.reference.as_deref().zip(desired.reference.as_deref()).is_some_and(|(found, expected)| found.eq_ignore_ascii_case(expected))
                || rule.expression.eq_ignore_ascii_case(&desired.expression)
        };
        let matching_rules = state.rules.iter().filter(|rule| matching(rule)).collect::<Vec<_>>();
        let request = match (matching_rules.as_slice(), wanted) {
            ([rule], Cache::Retire) if rule.reference == desired.reference && rule.description == desired.description => {
                let id = rule.id.as_ref().ok_or_else(|| failed("identify a cache rule", "missing cache rule ID"))?;
                self.request(Method::DELETE, &["zones", &self.zone, "rulesets", &state.id, "rules", id])?
            }
            ([rule], Cache::RespectOrigin) if rule.reference == desired.reference && rule.description == desired.description => {
                let id = rule.id.as_ref().ok_or_else(|| failed("identify a cache rule", "missing cache rule ID"))?;
                let changed = Rule { id: Some(id.clone()), ..desired.clone() };
                if **rule == changed {
                    return Ok(Some(CacheReceipt { ruleset: state.id, rule: id.clone(), version: state.version }));
                }
                self.request(Method::PATCH, &["zones", &self.zone, "rulesets", &state.id, "rules", id])?.json(&desired)
            }
            ([], Cache::Retire) => return Ok(None),
            ([], Cache::RespectOrigin) => self.request(Method::POST, &["zones", &self.zone, "rulesets", &state.id, "rules"])?.json(&desired),
            _ => return Err(failed("change a Cloudflare cache rule", format!("unrelated cache rules already match {host}"))),
        };
        let applied = match answer::<Ruleset>(request).await {
            Ok((applied, _)) => applied,
            Err(VendorsError::Answered { status: StatusCode::NOT_FOUND, .. }) if wanted == Cache::Retire => return Ok(None),
            Err(source) => return Err(source.mutation()),
        };
        let matched = applied.rules.iter().find(|rule| rule.reference == desired.reference && rule.description == desired.description);
        match (wanted, matched) {
            (Cache::Retire, None) => Ok(None),
            (Cache::RespectOrigin, Some(rule)) if rule.enabled == desired.enabled && rule.action == desired.action && rule.expression == desired.expression => rule
                .id
                .clone()
                .map(|id| Some(CacheReceipt { ruleset: applied.id, rule: id, version: applied.version }))
                .ok_or_else(|| failed("observe the Cloudflare cache rule mutation", format!("the cache rule for {host} returned no ID")).unconfirmed()),
            _ => Err(failed("observe the Cloudflare cache rule mutation", format!("the cache policy for {host} differs from its request")).unconfirmed()),
        }
    }

    fn owned(&self, found: &RemoteTunnel, identifies: impl FnOnce(&RemoteTunnel) -> bool) -> Result<Tunnel, VendorsError> {
        (identifies(found) && found.active()).then_some(Tunnel { id: found.id, status: found.status, account: self.account }).ok_or(VendorsError::AuthorityChanged)
    }

    fn tunnel_request(&self, method: Method, tunnel: &Tunnel, operation: &[&str]) -> Result<RequestBuilder, VendorsError> {
        (self.account == tunnel.account).then_some(()).ok_or(VendorsError::AuthorityChanged)?;
        let account = self.account.simple().to_string();
        let tunnel = tunnel.id.to_string();
        let path = ["accounts", account.as_str(), "cfd_tunnel", tunnel.as_str()].into_iter().chain(operation.iter().copied()).collect::<Vec<_>>();
        self.request(method, &path)
    }

    fn request(&self, method: Method, path: &[&str]) -> Result<RequestBuilder, VendorsError> { endpoint(path).map(|url| self.http.request(method, url).bearer_auth(self.token.expose_secret())) }

    async fn ruleset(&self) -> Result<Option<Ruleset>, VendorsError> {
        let path = ["zones", &self.zone, "rulesets", "phases", "http_request_cache_settings", "entrypoint"];
        match answer::<Ruleset>(self.request(Method::GET, &path)?).await {
            Ok((ruleset, _)) => Ok(Some(ruleset)),
            Err(VendorsError::Answered { status: StatusCode::NOT_FOUND, .. }) => Ok(None),
            Err(source) => Err(source),
        }
    }

    async fn create_ruleset(&self) -> Result<Ruleset, VendorsError> {
        let request = self.request(Method::POST, &["zones", &self.zone, "rulesets"])?.json(&serde_json::json!({
            "name": "Cache rules", "kind": "zone", "phase": "http_request_cache_settings", "rules": [],
        }));
        match answer::<Ruleset>(request).await.map_err(VendorsError::mutation) {
            Ok((ruleset, _)) => Ok(ruleset),
            Err(source) if matches!(source.status(), Some(StatusCode::CONFLICT | StatusCode::BAD_REQUEST)) => self.ruleset().await?.ok_or(source),
            Err(source) => Err(source),
        }
    }
}
