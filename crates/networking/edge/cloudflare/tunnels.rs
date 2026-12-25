use core::ops::Deref;
use core::time::Duration;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::future::join;
use futures::lock::Mutex;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use reqwest::{Method, RequestBuilder};
use secrecy::SecretString;
use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use tokio::time::{Instant, sleep};
use url::{Position, Url};
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Discovery, Looks, Lookup, Observation, Operation, Owner, Provider, ProviderError, Recorded, Refusal, Replay, Resource, Scope, Standing, Submission, Supplier};

use super::PROVIDER;
use crate::tunnels::{holds, hostname, service};
use crate::{Connector, Status, Tunnel};

// --- [VALUES] --------------------------------------------------------------------------

const MANAGED: &str = "cloudflare";

const CONCURRENT_READS: usize = 8;

static WRITING: Mutex<()> = Mutex::new(());

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Tunnels {
    client: Client,
    account: String,
}

impl Tunnels {
    #[must_use]
    pub fn new(client: Client, account: Uuid) -> Self { Self { client, account: account.simple().to_string() } }

    pub async fn connect(client: Client) -> Result<Self, ProviderError> {
        #[derive(Deserialize)]
        struct Account {
            id: Uuid,
            name: String,
        }

        let accounts = client.list::<Account>(|| client.request(Method::GET, ["accounts"])).await?;
        match accounts.as_slice() {
            [account] => Ok(Self::new(client, account.id)),
            [] => Err(PROVIDER.refuse("the token", "it reaches no account")),
            [..] => {
                let reached = accounts.iter().format_with(", ", |account, line| line(&format_args!("{} ({})", account.name, account.id.simple())));
                Err(PROVIDER.refuse(format_args!("a token reaching {reached}"), "a tunnel needs one account"))
            }
        }
    }

    pub async fn serve<E>(&self, held: &Recorded, routes: &BTreeMap<String, Option<Url>>, within: Duration, run: impl AsyncFnOnce(Connector) -> Result<(), E>) -> Result<String, E>
    where E: From<ProviderError> {
        let (started, id) = (Instant::now(), &held.identity.id);
        let token = async { self.client.read::<String>(self.request(Method::GET, &[id, "token"])?).await };
        let (found, token) = join(self.require(held), token).await;
        let found = found?;
        let standing = Tunnel::compare(&found, routes, PROVIDER);
        let mut version = match (standing, found.revision.as_deref().and_then(|version| version.parse().ok())) {
            _ if held.owner.is_none() => Err(PROVIDER.refuse(id, "changing it needs its recorded owner")),
            (Standing::Refused(refusal), _) => Err(PROVIDER.refuse(id, refusal)),
            (Standing::Settled, Some(version)) => Ok(version),
            _ => self.settle(id, routes).await,
        }?;
        let arguments = ["tunnel", "--no-autoupdate", "run"].map(str::to_owned).into();
        run(Connector { arguments, environment: BTreeMap::from([("TUNNEL_TOKEN".to_owned(), SecretString::from(token?))]) }).await?;

        let mut looks = Looks::default();
        loop {
            let (current, evidence) = match self.look(id, routes, version).await {
                Ok((_, None)) => break Ok(found.observed.hostname),
                Ok((current, Some(unserved))) => (current, unserved),
                Err(error) if error.refusal().is_some() => break Err(error.into()),
                Err(unread) => (version, unread),
            };
            match looks.after(evidence.retry_after()).min(within.saturating_sub(started.elapsed())) {
                wait if wait.is_zero() => break Err(evidence.unconfirmed().into()),
                wait => sleep(wait).await,
            }
            version = current;
        }
    }

    async fn look(&self, id: &str, routes: &BTreeMap<String, Option<Url>>, version: i64) -> Result<(i64, Option<ProviderError>), ProviderError> {
        let replicas = self.client.find::<Vec<Replica>>(["accounts", &self.account, "cfd_tunnel", id, "connections"]).await?;
        let connected = replicas.into_iter().flatten().filter(Replica::is_connected).collect::<Vec<_>>();
        let version = match connected.iter().filter_map(|replica| replica.config_version).max() {
            Some(newest) if newest > version => self.settle(id, routes).await?,
            _ => version,
        };
        let behind = connected.iter().filter(|replica| replica.config_version != Some(version)).collect::<Vec<_>>();
        let unserved = match (connected.as_slice(), behind.as_slice()) {
            ([], _) => {
                self.native(id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
                Some(PROVIDER.refuse(id, Refusal::State("no connector is connected to it")))
            }
            (_, []) => None,
            (_, behind) => {
                let held = |replica: &Replica| replica.config_version.map_or_else(|| "no configuration".to_owned(), |held| format!("configuration {held}"));
                let behind = behind.iter().format_with(", ", |replica, line| line(&format_args!("{} ({})", replica.id, held(replica))));
                Some(PROVIDER.refuse(format_args!("tunnel {id} with connector {behind}"), Refusal::State("the connector does not run its current routes")))
            }
        };
        Ok((version, unserved))
    }

    async fn settle(&self, id: &str, routes: &BTreeMap<String, Option<Url>>) -> Result<i64, ProviderError> {
        let wanted = routes.iter().map(|(host, origin)| Ok((hostname(host)?, origin.as_ref().map(connectable).transpose()?)));
        let wanted = wanted.collect::<Result<BTreeMap<_, _>, ProviderError>>()?;
        let _writing = WRITING.lock().await;
        let Versioned { version, config } = self.configuration(id).await?;
        match config {
            Some(config) if holds(&config.routes(), routes) => Ok(version),
            config => {
                let latest = config.as_ref().map_or(i64::MAX, |_| version + 1);
                let next = config.unwrap_or_default().routing(wanted);
                let written = self.client.write::<Versioned>(self.request(Method::PUT, &[id, "configurations"])?.json(&json!({ "config": next }))).await?.version;
                let replaced = "it holds this change, which replaced another one written at the same moment. Apply the other one again";
                (written <= latest).then_some(written).ok_or_else(|| PROVIDER.refuse(id, Refusal::State(replaced)).unconfirmed())
            }
        }
    }

    fn request(&self, method: Method, path: &[&str]) -> Result<RequestBuilder, ProviderError> {
        self.client.request(method, ["accounts", &self.account, "cfd_tunnel"].into_iter().chain(path.iter().copied()))
    }

    async fn native(&self, id: &str) -> Result<Option<Native>, ProviderError> {
        Ok(self.client.find::<Native>(["accounts", &self.account, "cfd_tunnel", id]).await?.filter(|found| found.deleted_at.is_none()))
    }

    async fn natives(&self, name: Option<&str>) -> Result<Vec<Native>, ProviderError> {
        self.client.list(|| Ok(self.request(Method::GET, &[])?.query(&[("is_deleted", Some("false")), ("name", name)]))).await
    }

    async fn configuration(&self, id: &str) -> Result<Versioned, ProviderError> { self.client.read(self.request(Method::GET, &[id, "configurations"])?).await }

    async fn observe(&self, native: Native) -> Result<Observation<Tunnel>, ProviderError> {
        let Native { id, name, config_src, remote_config, status, .. } = native;
        let is_managed = config_src.map_or(remote_config == Some(true), |source| source == MANAGED);
        let held = if is_managed { Some(self.configuration(&id).await?) } else { None };
        let revision = held.as_ref().map(|held| held.version.to_string());
        let routes = held.map(|held| held.config.unwrap_or_default().routes());
        let tunnel = Tunnel { status, hostname: format!("{id}.cfargotunnel.com"), routes };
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

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.account.clone())) }
}

#[async_trait]
impl Supplier<Tunnel> for Tunnels {
    fn list(&self) -> Discovery<'_, Tunnel> {
        let natives = stream::once(self.natives(None)).map_ok(|natives| stream::iter(natives).map(|native| self.observe(native)).buffered(CONCURRENT_READS));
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
        let created = self.client.write::<Native>(self.request(Method::POST, &[])?.json(&json!({ "name": name, "config_src": MANAGED }))).await?;
        Ok(Submission::new(created.id, None))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Tunnel>, change: &<Tunnel as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.settle(&found.identity.id, change).await.map(|_| None)
    }

    async fn delete(&self, found: &Observation<Tunnel>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let path = ["accounts", &self.account, "cfd_tunnel", id];
        let deleting = async {
            self.client.delete(path.into_iter().chain(["connections"])).await?;
            self.client.delete(path).await.map_err(ProviderError::unconfirmed)
        };
        match deleting.await {
            Err(_) if matches!(self.native(id).await, Ok(None)) => Ok(None),
            deleted => deleted.map(|()| None),
        }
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
        let ingress = wanted.into_iter().fold(self.ingress, routed);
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

impl Replica {
    fn is_connected(&self) -> bool { self.conns.as_ref().is_some_and(|connections| !connections.is_empty()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn pattern<'wire, D>(value: D) -> Result<Option<String>, D::Error>
where D: Deserializer<'wire> {
    let name = Option::<String>::deserialize(value)?.filter(|name| !matches!(name.as_str(), "" | "*"));
    Ok(name.map(|name| hostname(&name).unwrap_or(name)))
}

fn connectable(origin: &Url) -> Result<String, ProviderError> {
    match (origin.scheme(), &origin[Position::BeforePath..]) {
        ("unix" | "unix+tls", _) => Ok(service(origin)),
        (_, "" | "/") if origin.has_host() => Ok(service(origin)),
        _ => Err(PROVIDER.refuse(origin, "an origin is a scheme, a host and a port. The path of the request is passed on")),
    }
}

fn routed(mut rules: Vec<Ingress>, (host, service): (String, Option<String>)) -> Vec<Ingress> {
    let first = rules.iter().position(|rule| rule.answers(&host)).unwrap_or(rules.len());
    let (replaced, later): (Vec<_>, Vec<_>) = rules.split_off(first).into_iter().partition(|rule| rule.answers_every_path() && rule.hostname.as_ref() == Some(&host));
    let options = replaced.into_iter().next().map_or_default(|rule| rule.options);
    let route = service.map(|service| Ingress { hostname: Some(host), path: None, service, options });
    rules.into_iter().chain(route).chain(later).collect()
}
