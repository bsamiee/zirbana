use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::OptionFuture;
use futures::{StreamExt, TryFutureExt, lock::Mutex, stream};
use itertools::{Either, Itertools};
use reqwest::Method;
use secrecy::SecretString;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::cloudflare::{Account, Client};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Resource, Scope, Submission, Supplier, observed};

use crate::hostnames::hostname;
use crate::tunnels::{Connector, Program, Status, Tunnel, TunnelProvider, normalize_routes};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;
const CONFIG_SOURCE: &str = "cloudflare";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Tunnels {
    api: Client,
    account: String,
}

impl Tunnels {
    pub async fn open(account: Account) -> Result<Self, ProviderError> {
        let id = account.id().await?;
        Ok(Self { api: account.client.at(["accounts", &id, "cfd_tunnel"])?.into(), account: id })
    }

    async fn apply_routes(&self, id: &str, routes: &BTreeMap<String, Option<Url>>) -> Result<i64, ProviderError> {
        static CONFIG_WRITES: Mutex<()> = Mutex::new(());
        let changes = normalize_routes(routes, PROVIDER)?;
        let _writing = CONFIG_WRITES.lock().await;
        let ConfigurationRevision { version, config } = self.configuration(id).await?;
        match config.unwrap_or_default() {
            config if changes.iter().all(|(host, service)| config.matches(host, service.as_deref())) => Ok(version),
            config => {
                let next = config.with_routes(changes);
                let written = self.api.write::<ConfigurationRevision>(self.api.request(Method::PUT, [id, "configurations"])?.json(&json!({ "config": next }))).await?.version;
                let replaced = "it holds this change, which replaced another one written at the same moment. Apply the other one again";
                (written == version.saturating_add(1)).then_some(written).ok_or_else(|| PROVIDER.refuse(id, Refusal::State(replaced)).unconfirmed())
            }
        }
    }

    async fn active_tunnel(&self, id: &str) -> Result<Option<TunnelDetails>, ProviderError> { Ok(self.api.find::<TunnelDetails>([id]).await?.filter(|tunnel| tunnel.deleted_at.is_none())) }

    async fn active_tunnels(&self, name: Option<&str>) -> Result<Vec<TunnelDetails>, ProviderError> {
        self.api.list(|| Ok(self.api.request(Method::GET, [])?.query(&[("is_deleted", Some("false")), ("name", name)]))).await
    }

    async fn configuration(&self, id: &str) -> Result<ConfigurationRevision, ProviderError> { self.api.read(self.api.request(Method::GET, [id, "configurations"])?).await }

    async fn observe(&self, TunnelDetails { id, name, config_src, remote_config, status, .. }: TunnelDetails) -> Result<Observation<Tunnel>, ProviderError> {
        let is_remote = config_src.as_deref().map_or(remote_config == Some(true), |source| source == CONFIG_SOURCE);
        let configuration = OptionFuture::from(is_remote.then(|| self.configuration(&id))).await.transpose()?;
        let (revision, routes, shadowed) = match configuration {
            Some(current) => {
                let (routes, shadowed) = current.config.unwrap_or_default().routes();
                (Some(current.version.to_string()), Some(routes), shadowed)
            }
            None => (None, None, BTreeSet::new()),
        };
        let tunnel = Tunnel { status, hostname: tunnel_hostname(&id), routes, shadowed };
        let owner = Owner::named("tunnel", &name);
        Ok(Observation { name: Some(name), revision, ..Observation::new(&id, &id, owner, true, tunnel) })
    }
}

#[async_trait]
impl TunnelProvider for Tunnels {
    async fn connector(&self, tunnel: &Observation<Tunnel>) -> Result<Connector, ProviderError> {
        let token = self.api.read::<String>(self.api.request(Method::GET, [tunnel.identity.id.as_str(), "token"])?).await?;
        let arguments = ["tunnel", "--no-autoupdate", "run"].map(str::to_owned).into();
        Ok(Connector { program: Program::Cloudflared, arguments, environment: BTreeMap::from([("TUNNEL_TOKEN".to_owned(), SecretString::from(token))]) })
    }

    async fn connected_revisions(&self, id: &str) -> Result<BTreeMap<String, Option<String>>, ProviderError> {
        let replicas = self.api.find::<Vec<Replica>>([id, "connections"]).await?;
        let connected = replicas.into_iter().flatten().filter(|replica| replica.conns.iter().flatten().any(|connection| !connection.is_pending_reconnect));
        Ok(connected.map(|replica| (replica.id, replica.config_version.map(|version| version.to_string()))).collect())
    }
}

#[async_trait]
impl Scope for Tunnels {
    fn provider(&self) -> Provider { PROVIDER }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.account.clone())) }
}

#[async_trait]
impl Supplier<Tunnel> for Tunnels {
    fn list(&self) -> Discovery<'_, Tunnel> {
        let rows = self.active_tunnels(None).map_ok(|tunnels| stream::iter(tunnels.into_iter().map(Ok))).try_flatten_stream();
        observed(rows.boxed(), |tunnel| self.observe(tunnel))
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Tunnel>>, ProviderError> {
        let tunnel = match lookup {
            Lookup::Id(id) => self.active_tunnel(id).await?,
            Lookup::Owner(owner) => {
                let name = Owner::name("tunnel", owner);
                PROVIDER.unique(lookup, self.active_tunnels(Some(&name)).await?.into_iter().filter(|tunnel| tunnel.name == name))?
            }
        };
        OptionFuture::from(tunnel.map(|tunnel| self.observe(tunnel))).await.transpose()
    }

    async fn create(&self, (): <Tunnel as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = Owner::name("tunnel", owner);
        let created = self.api.write::<TunnelDetails>(self.api.request(Method::POST, [])?.json(&json!({ "name": name, "config_src": CONFIG_SOURCE }))).await?;
        Ok(Submission::new(created.id, None))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, tunnel: &Observation<Tunnel>, change: &<Tunnel as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.apply_routes(&tunnel.identity.id, change).await.map(|_| None)
    }

    async fn delete(&self, tunnel: &Observation<Tunnel>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = tunnel.identity.id.as_str();
        self.api.delete([id, "connections"]).await?;
        self.api.delete([id]).await.map(|()| None).map_err(ProviderError::unconfirmed)
    }
}

// --- [RESPONSES]

#[derive(Deserialize)]
struct TunnelDetails {
    id: String,
    name: String,
    config_src: Option<String>,
    remote_config: Option<bool>,
    #[serde(default)]
    status: Status,
    deleted_at: Option<String>,
}

#[derive(Deserialize)]
struct ConfigurationRevision {
    version: i64,
    config: Option<Configuration>,
}

#[derive(Deserialize)]
struct Replica {
    id: String,
    config_version: Option<i64>,
    conns: Option<Vec<Connection>>,
}

#[derive(Deserialize)]
struct Connection {
    #[serde(default)]
    is_pending_reconnect: bool,
}

// --- [INGRESS]

#[derive(Default, Deserialize, Serialize)]
struct Configuration {
    #[serde(default)]
    ingress: Vec<IngressRule>,
    #[serde(flatten)]
    settings: Map<String, Value>,
}

impl Configuration {
    fn origin(&self, host: &str) -> Option<&str> {
        let rule = self.ingress.iter().find(|rule| rule.matches(host))?;
        (rule.hostname.as_deref() == Some(host)).then_some(rule.service.as_str())
    }

    fn matches(&self, host: &str, service: Option<&str>) -> bool {
        match service {
            Some(_) => self.origin(host) == service,
            None => !self.ingress.iter().any(|rule| rule.matches_all_paths() && rule.hostname.as_deref() == Some(host)),
        }
    }

    fn routes(&self) -> (BTreeMap<String, String>, BTreeSet<String>) {
        let hosts = self.ingress.iter().filter(|rule| rule.matches_all_paths()).filter_map(|rule| rule.hostname.as_deref());
        hosts.unique().partition_map(|host| match self.origin(host) {
            Some(service) => Either::Left((host.to_owned(), service.to_owned())),
            None => Either::Right(host.to_owned()),
        })
    }

    fn with_routes(self, changes: BTreeMap<String, Option<String>>) -> Self {
        let withdrawals_first = changes.into_iter().sorted_by_key(|(_, service)| service.is_some());
        let ingress = withdrawals_first.fold(self.ingress, replace_route);
        let has_fallback = ingress.last().is_some_and(|rule| rule.hostname.is_none() && rule.matches_all_paths());
        let fallback = (!has_fallback).then(|| IngressRule { hostname: None, path: None, service: "http_status:404".to_owned(), options: Map::new() });
        Self { ingress: ingress.into_iter().chain(fallback).collect(), ..self }
    }
}

#[derive(Deserialize, Serialize)]
struct IngressRule {
    #[serde(default, deserialize_with = "deserialize_hostname", skip_serializing_if = "Option::is_none")]
    hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    service: String,
    #[serde(flatten)]
    options: Map<String, Value>,
}

impl IngressRule {
    fn matches_all_paths(&self) -> bool { self.path.as_deref().is_none_or(str::is_empty) }

    fn matches(&self, host: &str) -> bool { self.matches_all_paths() && self.hostname.as_deref().is_none_or(|name| name.strip_prefix('*').map_or(name == host, |suffix| host.ends_with(suffix))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn tunnel_hostname(id: &str) -> String { format!("{id}.cfargotunnel.com") }

fn deserialize_hostname<'wire, D>(value: D) -> Result<Option<String>, D::Error>
where D: Deserializer<'wire> {
    let name = Option::<String>::deserialize(value)?.filter(|name| !matches!(name.as_str(), "" | "*"));
    Ok(name.map(|name| hostname(&name, PROVIDER).unwrap_or(name)))
}

fn replace_route(mut rules: Vec<IngressRule>, (host, service): (String, Option<String>)) -> Vec<IngressRule> {
    let first = rules.iter().position(|rule| rule.matches(&host)).unwrap_or(rules.len());
    let (replaced, later): (Vec<_>, Vec<_>) = rules.split_off(first).into_iter().partition(|rule| rule.matches_all_paths() && rule.hostname.as_ref() == Some(&host));
    let options = replaced.into_iter().next().map_or_default(|rule| rule.options);
    let route = service.map(|service| IngressRule { hostname: Some(host), path: None, service, options });
    rules.into_iter().chain(route).chain(later).collect()
}
