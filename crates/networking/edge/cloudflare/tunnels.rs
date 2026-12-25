use core::ops::Deref;
use core::time::Duration;
use std::collections::BTreeMap;

use async_trait::async_trait;
use backon::{ExponentialBuilder, Retryable};
use futures::lock::Mutex;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use reqwest::{Method, RequestBuilder};
use secrecy::SecretString;
use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use tokio::time::Instant;
use url::{Position, Url};
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Provider, ProviderError, Recorded, Refusal, Replay, Resource, Scope, Standing, Submission, Supplier};

use super::PROVIDER;
use crate::tunnels::{hostname, service};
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

    pub async fn serve<E>(
        &self,
        held: &Recorded,
        routes: &BTreeMap<String, Option<Url>>,
        within: Duration,
        run: impl AsyncFnOnce(Connector) -> Result<(), E>,
    ) -> Result<Observation<Tunnel>, E>
    where
        E: From<ProviderError>,
    {
        let started = Instant::now();
        self.change(held, routes, Uuid::nil()).await?;
        let token = self.client.read::<String>(self.request(Method::GET, &[&held.identity.id, "token"])?).await?;
        let arguments = ["tunnel", "--no-autoupdate", "run"].map(str::to_owned).into();
        run(Connector { arguments, environment: BTreeMap::from([("TUNNEL_TOKEN".to_owned(), SecretString::from(token))]) }).await?;
        let waits = ExponentialBuilder::default().with_jitter().without_max_times().with_max_delay(Duration::from_secs(5));
        let left = |wait: Duration| wait.min(within.saturating_sub(started.elapsed()));
        Ok((|| self.served(held, routes)).retry(waits).when(|error| !error.rejected()).adjust(|_, wait| wait.map(left).filter(|wait| !wait.is_zero())).await?)
    }

    async fn served(&self, held: &Recorded, routes: &BTreeMap<String, Option<Url>>) -> Result<Observation<Tunnel>, ProviderError> {
        let id = &held.identity.id;
        let found = self.require(held).await?;
        let served = match Tunnel::compare(&found, routes, PROVIDER) {
            Standing::Settled => {
                let replicas = self.client.read::<Vec<Replica>>(self.request(Method::GET, &[id, "connections"])?).await?;
                let connected = replicas.into_iter().filter(Replica::is_connected);
                let (current, behind) = connected.partition::<Vec<_>, _>(|replica| found.revision == Some(replica.version().to_string()));
                match (current.as_slice(), behind.as_slice()) {
                    ([_, ..], []) => Ok(found),
                    ([], []) => Err(PROVIDER.refuse(id, Refusal::State("no connector is connected to it"))),
                    (_, behind) => {
                        let behind = behind.iter().format_with(", ", |replica, line| line(&format_args!("{} (configuration {})", replica.id, replica.version())));
                        Err(PROVIDER.refuse(format_args!("tunnel {id} with connector {behind}"), Refusal::State("the connector does not run its current routes")))
                    }
                }
            }
            _ => {
                self.change(held, routes, Uuid::nil()).await?;
                Err(PROVIDER.refuse(id, Refusal::State("other changes keep replacing its routes")))
            }
        };
        served.map_err(ProviderError::unconfirmed)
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
        let routes = held.map(|held| {
            let rules = held.config.unwrap_or_default().ingress;
            rules.iter().filter_map(|rule| Some((rule.hostname.clone()?, reached(&rules, rule.hostname.as_deref()?)?.1.service.clone()))).collect()
        });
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
        let id = &found.identity.id;
        let wanted = change.iter().map(|(host, origin)| Ok((hostname(host)?, origin.as_ref().map(connectable).transpose()?))).collect::<Result<BTreeMap<_, _>, ProviderError>>()?;
        let _writing = WRITING.lock().await;
        let held = self.configuration(id).await?;
        let expected = held.config.is_some().then_some(held.version + 1);
        let Configuration { ingress, settings } = held.config.unwrap_or_default();
        let next = Configuration { ingress: closed(wanted.into_iter().fold(ingress, routed)), settings };
        let written = self.client.write::<Versioned>(self.request(Method::PUT, &[id, "configurations"])?.json(&json!({ "config": next }))).await?;
        let is_next = expected.is_none_or(|expected| written.version <= expected);
        let replaced = "it holds this change, which replaced another one written at the same moment. Apply the other one again";
        is_next.then_some(None).ok_or_else(|| PROVIDER.refuse(id, Refusal::State(replaced)).unconfirmed())
    }

    async fn delete(&self, found: &Observation<Tunnel>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let path = ["accounts", &self.account, "cfd_tunnel", id];
        let deleting = async {
            self.client.delete(path.into_iter().chain(["connections"])).await?;
            self.client.delete(path).await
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
    fn matches_every_path(&self) -> bool { self.path.as_deref().is_none_or(str::is_empty) }

    fn is_for(&self, host: &str) -> bool { self.hostname.as_deref() == Some(host) }

    fn is_broader(&self, host: &str) -> bool { self.hostname.as_deref().is_none_or(|held| held != host && held.strip_prefix('*').is_some_and(|suffix| host.ends_with(suffix))) }

    fn answers(&self, host: &str) -> bool { self.matches_every_path() && (self.is_for(host) || self.is_broader(host)) }
}

#[derive(Deserialize)]
struct Replica {
    id: String,
    config_version: Option<i64>,
    conns: Option<Vec<IgnoredAny>>,
}

impl Replica {
    fn is_connected(&self) -> bool { self.conns.as_ref().is_some_and(|connections| !connections.is_empty()) }

    fn version(&self) -> i64 { self.config_version.unwrap_or_default() }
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

fn reached<'rule>(rules: &'rule [Ingress], host: &str) -> Option<(usize, &'rule Ingress)> { rules.iter().enumerate().find(|(_, rule)| rule.answers(host)).filter(|(_, rule)| rule.is_for(host)) }

fn routed(mut rules: Vec<Ingress>, (host, service): (String, Option<String>)) -> Vec<Ingress> {
    let is_wildcard = host.starts_with('*');
    let place = reached(&rules, &host).map(|(place, _)| place);
    let place = place.or_else(|| rules.iter().position(|rule| rule.is_broader(&host) && (rule.matches_every_path() || !is_wildcard))).unwrap_or(rules.len());
    let replaced = rules.extract_if(place.., |rule| rule.is_for(&host) && rule.matches_every_path()).collect::<Vec<_>>();
    let options = replaced.into_iter().next().map_or_default(|rule| rule.options);
    let route = service.map(|service| Ingress { hostname: Some(host), path: None, service, options });
    rules.splice(place..place, route).for_each(drop);
    rules
}

fn closed(rules: Vec<Ingress>) -> Vec<Ingress> {
    let is_closed = rules.last().is_some_and(|rule| rule.hostname.is_none() && rule.matches_every_path());
    let last = (!is_closed).then(|| Ingress { hostname: None, path: None, service: "http_status:404".to_owned(), options: Map::new() });
    rules.into_iter().chain(last).collect()
}
