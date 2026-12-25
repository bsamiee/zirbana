use core::ops::Deref;
use core::time::Duration;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::future::join;
use futures::lock::Mutex;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use reqwest::Method;
use secrecy::SecretString;
use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use tokio::time::{Instant, sleep};
use url::{Position, Url};
use uuid::Uuid;
use zirbana_accounts::cloudflare::{Account, Client};
use zirbana_accounts::{Discovery, Looks, Lookup, Observation, Operation, Owner, Provider, ProviderError, Recorded, Refusal, Replay, Resource, Scope, Standing, Submission, Supplier};

use crate::hostnames::hostname;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

const MANAGED: &str = "cloudflare";

static WRITING: Mutex<()> = Mutex::new(());

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Inactive,
    Down,
    Degraded,
    Healthy,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tunnel {
    pub status: Status,
    pub hostname: String,
    pub routes: Option<BTreeMap<String, String>>,
}

impl Resource for Tunnel {
    type Change<'input> = BTreeMap<String, Option<Url>>;
    type Request<'input> = ();

    fn compare(found: &Observation<Self>, change: &Self::Change<'_>, _: Provider) -> Standing {
        match &found.observed.routes {
            None => Standing::Refused(Refusal::State("its routes are configured where its connector runs")),
            Some(routes) if stated(change).is_ok_and(|wanted| holds(routes, &wanted)) => Standing::Settled,
            Some(_) => Standing::Differs,
        }
    }
}

#[derive(Debug)]
pub struct Connector {
    pub arguments: Vec<String>,
    pub environment: BTreeMap<String, SecretString>,
}

#[derive(Debug, Clone)]
pub struct Tunnels {
    api: Client,
    account: Account,
}

impl Tunnels {
    pub async fn open(account: Account) -> Result<Self, ProviderError> { Ok(Self { api: account.at(["cfd_tunnel"]).await?, account }) }

    pub async fn serve<E>(&self, held: &Recorded, routes: &BTreeMap<String, Option<Url>>, within: Duration, run: impl AsyncFnOnce(Connector) -> Result<(), E>) -> Result<String, E>
    where E: From<ProviderError> {
        let (started, id) = (Instant::now(), held.identity.id.as_str());
        let token = async { self.api.read::<String>(self.api.request(Method::GET, [id, "token"])?).await };
        let (changed, token) = join(self.change(held, routes, Uuid::nil()), token).await;
        changed?;
        let arguments = ["tunnel", "--no-autoupdate", "run"].map(str::to_owned).into();
        run(Connector { arguments, environment: BTreeMap::from([("TUNNEL_TOKEN".to_owned(), SecretString::from(token?))]) }).await?;

        let mut looks = Looks::default();
        loop {
            let evidence = match self.look(id, routes).await {
                Ok(None) => return Ok(address(id)),
                Err(error) if error.refusal().is_some() => return Err(error.into()),
                Ok(Some(evidence)) | Err(evidence) => evidence,
            };
            match looks.after(evidence.retry_after()).min(within.saturating_sub(started.elapsed())) {
                Duration::ZERO => return Err(evidence.unconfirmed().into()),
                wait => sleep(wait).await,
            }
        }
    }

    async fn look(&self, id: &str, routes: &BTreeMap<String, Option<Url>>) -> Result<Option<ProviderError>, ProviderError> {
        let replicas = self.api.find::<Vec<Replica>>([id, "connections"]).await?;
        let connected = replicas.into_iter().flatten().filter(|replica| replica.conns.as_ref().is_some_and(|held| !held.is_empty())).collect::<Vec<_>>();
        if connected.is_empty() {
            self.native(id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
            return Ok(Some(PROVIDER.refuse(id, Refusal::State("no connector is connected to it"))));
        }
        let version = self.settle(id, routes).await?;
        let held = |replica: &Replica| replica.config_version.map_or_else(|| "no configuration".to_owned(), |held| format!("configuration {held}"));
        let behind = connected.iter().filter(|replica| replica.config_version != Some(version)).map(|replica| format!("{} ({})", replica.id, held(replica))).join(", ");
        Ok((!behind.is_empty()).then(|| PROVIDER.refuse(format_args!("tunnel {id} with connector {behind}"), Refusal::State("the connector does not run its current routes"))))
    }

    async fn settle(&self, id: &str, routes: &BTreeMap<String, Option<Url>>) -> Result<i64, ProviderError> {
        let wanted = stated(routes)?;
        let _writing = WRITING.lock().await;
        let Versioned { version, config } = self.configuration(id).await?;
        match config {
            Some(config) if holds(&config.routes(), &wanted) => Ok(version),
            config => {
                let latest = config.as_ref().map_or(i64::MAX, |_| version + 1);
                let next = config.unwrap_or_default().routing(wanted);
                let written = self.api.write::<Versioned>(self.api.request(Method::PUT, [id, "configurations"])?.json(&json!({ "config": next }))).await?.version;
                let replaced = "it holds this change, which replaced another one written at the same moment. Apply the other one again";
                (written <= latest).then_some(written).ok_or_else(|| PROVIDER.refuse(id, Refusal::State(replaced)).unconfirmed())
            }
        }
    }

    async fn native(&self, id: &str) -> Result<Option<Native>, ProviderError> { Ok(self.api.find::<Native>([id]).await?.filter(|found| found.deleted_at.is_none())) }

    async fn natives(&self, name: Option<&str>) -> Result<Vec<Native>, ProviderError> {
        self.api.list(|| Ok(self.api.request(Method::GET, [])?.query(&[("is_deleted", Some("false")), ("name", name)]))).await
    }

    async fn configuration(&self, id: &str) -> Result<Versioned, ProviderError> { self.api.read(self.api.request(Method::GET, [id, "configurations"])?).await }

    async fn observe(&self, native: Native) -> Result<Observation<Tunnel>, ProviderError> {
        let Native { id, name, config_src, remote_config, status, .. } = native;
        let is_managed = config_src.map_or(remote_config == Some(true), |source| source == MANAGED);
        let held = if is_managed { Some(self.configuration(&id).await?) } else { None };
        let revision = held.as_ref().map(|held| held.version.to_string());
        let routes = held.map(|held| held.config.unwrap_or_default().routes());
        let tunnel = Tunnel { status, hostname: address(&id), routes };
        let owner = Owner::named("tunnel", &name);
        Ok(Observation { name: Some(name), revision, ..Observation::new(&id, &id, owner, true, tunnel) })
    }
}

impl Deref for Tunnels {
    type Target = dyn Supplier<Tunnel>;

    fn deref(&self) -> &Self::Target { self }
}

#[async_trait]
impl Scope for Tunnels {
    fn provider(&self) -> Provider { PROVIDER }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.account.account().await }
}

#[async_trait]
impl Supplier<Tunnel> for Tunnels {
    fn list(&self) -> Discovery<'_, Tunnel> {
        let natives = stream::once(self.natives(None)).map_ok(|natives| stream::iter(natives).map(|native| self.observe(native)).buffered(8));
        natives.try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Tunnel>>, ProviderError> {
        let found = match lookup {
            Lookup::Id(id) => self.native(id).await?,
            Lookup::Owner(owner) => {
                let name = Owner::name("tunnel", owner);
                PROVIDER.unique(lookup, self.natives(Some(&name)).await?.into_iter().filter(|found| found.name == name))?
            }
        };
        match found {
            Some(native) => self.observe(native).await.map(Some),
            None => Ok(None),
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, (): <Tunnel as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = Owner::name("tunnel", owner);
        let created = self.api.write::<Native>(self.api.request(Method::POST, [])?.json(&json!({ "name": name, "config_src": MANAGED }))).await?;
        Ok(Submission::new(created.id, None))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Tunnel>, change: &<Tunnel as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.settle(&found.identity.id, change).await.map(|_| None)
    }

    async fn delete(&self, found: &Observation<Tunnel>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = found.identity.id.as_str();
        self.api.delete([id, "connections"]).await?;
        self.api.delete([id]).await.map(|()| None).map_err(ProviderError::unconfirmed)
    }
}

#[derive(Deserialize)]
struct Native {
    id: String,
    name: String,
    config_src: Option<String>,
    remote_config: Option<bool>,
    #[serde(default)]
    status: Status,
    deleted_at: Option<String>,
}

#[derive(Deserialize)]
struct Versioned {
    version: i64,
    config: Option<Configuration>,
}

#[derive(Default, Deserialize, Serialize)]
struct Configuration {
    #[serde(default)]
    ingress: Vec<Ingress>,
    #[serde(flatten)]
    settings: Map<String, Value>,
}

impl Configuration {
    fn routes(&self) -> BTreeMap<String, String> {
        let route = |rule: &Ingress| {
            let host = rule.hostname.as_deref()?;
            let first = self.ingress.iter().find(|earlier| earlier.answers(host)).filter(|first| first.hostname.as_deref() == Some(host))?;
            Some((host.to_owned(), first.service.clone()))
        };
        self.ingress.iter().filter_map(route).collect()
    }

    fn routing(self, wanted: BTreeMap<String, Option<String>>) -> Self {
        let withdrawn_first = wanted.into_iter().sorted_by_key(|(_, service)| service.is_some());
        let ingress = withdrawn_first.fold(self.ingress, routed);
        let is_closed = ingress.last().is_some_and(|rule| rule.hostname.is_none() && rule.answers_every_path());
        let last = (!is_closed).then(|| Ingress { hostname: None, path: None, service: "http_status:404".to_owned(), options: Map::new() });
        Self { ingress: ingress.into_iter().chain(last).collect(), ..self }
    }
}

#[derive(Deserialize, Serialize)]
struct Ingress {
    #[serde(default, deserialize_with = "pattern", skip_serializing_if = "Option::is_none")]
    hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    service: String,
    #[serde(flatten)]
    options: Map<String, Value>,
}

impl Ingress {
    fn answers_every_path(&self) -> bool { self.path.as_deref().is_none_or(str::is_empty) }

    fn answers(&self, host: &str) -> bool {
        let covers = |held: &String| held.strip_prefix('*').map_or(held == host, |domain| host.ends_with(domain));
        self.answers_every_path() && self.hostname.as_ref().is_none_or(covers)
    }
}

#[derive(Deserialize)]
struct Replica {
    id: String,
    config_version: Option<i64>,
    conns: Option<Vec<IgnoredAny>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn address(id: &str) -> String { format!("{id}.cfargotunnel.com") }

fn pattern<'wire, D>(value: D) -> Result<Option<String>, D::Error>
where D: Deserializer<'wire> {
    let name = Option::<String>::deserialize(value)?.filter(|name| !matches!(name.as_str(), "" | "*"));
    Ok(name.map(|name| hostname(&name).unwrap_or(name)))
}

fn stated(change: &BTreeMap<String, Option<Url>>) -> Result<BTreeMap<String, Option<String>>, ProviderError> {
    change.iter().map(|(host, origin)| Ok((hostname(host)?, origin.as_ref().map(service).transpose()?))).collect()
}

fn holds(routes: &BTreeMap<String, String>, wanted: &BTreeMap<String, Option<String>>) -> bool { wanted.iter().all(|(host, service)| routes.get(host) == service.as_ref()) }

fn service(origin: &Url) -> Result<String, ProviderError> {
    let is_connectable = matches!(origin.scheme(), "unix" | "unix+tls") || origin.has_host() && matches!(&origin[Position::BeforePath..], "" | "/");
    is_connectable.then(|| origin.as_str().trim_end_matches('/').to_owned()).ok_or_else(|| PROVIDER.refuse(origin, "an origin is a scheme, a host and a port. The path of the request is passed on"))
}

fn routed(mut rules: Vec<Ingress>, (host, service): (String, Option<String>)) -> Vec<Ingress> {
    let first = rules.iter().position(|rule| rule.answers(&host)).unwrap_or(rules.len());
    let (replaced, later): (Vec<_>, Vec<_>) = rules.split_off(first).into_iter().partition(|rule| rule.answers_every_path() && rule.hostname.as_ref() == Some(&host));
    let options = replaced.into_iter().next().map_or_default(|rule| rule.options);
    let route = service.map(|service| Ingress { hostname: Some(host), path: None, service, options });
    rules.into_iter().chain(route).chain(later).collect()
}
