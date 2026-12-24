use core::cmp::Reverse;
use core::ops::Deref;
use core::time::Duration;
use std::collections::BTreeMap;

use async_trait::async_trait;
use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use reqwest::{Method, RequestBuilder, StatusCode};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Recorded, Refusal, Replay, Resource, Scope, Submission, Supplier};

use super::PROVIDER;
use crate::tunnels::{hostname, service};
use crate::{Connector, Status, Tunnel};

// --- [VALUES] --------------------------------------------------------------------------

const MANAGED: &str = "cloudflare";

const CONCURRENT_READS: usize = 8;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Tunnels {
    client: Client,
    id: Uuid,
    account: String,
}

impl Tunnels {
    #[must_use]
    pub fn new(client: Client, account: Uuid) -> Self { Self { client, id: account, account: account.simple().to_string() } }

    #[must_use]
    pub const fn id(&self) -> Uuid { self.id }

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
        request: Uuid,
        run: impl AsyncFnOnce(Connector) -> Result<(), E>,
        within: Duration,
    ) -> Result<Observation<Tunnel>, E>
    where
        E: From<ProviderError>,
    {
        self.change(held, routes, request).await?;
        let token = self.client.read::<String>(self.request(Method::GET, &[&held.identity.id, "token"])?).await?;
        let arguments = ["tunnel", "--no-autoupdate", "run"].map(str::to_owned).into();
        run(Connector { arguments, environment: BTreeMap::from([("TUNNEL_TOKEN".to_owned(), SecretString::from(token))]) }).await?;
        let connected = async || {
            let found = self.require(held).await?;
            let is_healthy = found.observed.status == Status::Healthy;
            is_healthy.then_some(found).ok_or_else(|| PROVIDER.refuse(&held.identity.id, Refusal::State("no healthy connector serves it")).unconfirmed())
        };
        let waits = ExponentialBuilder::default().with_jitter().without_max_times().with_max_delay(Duration::from_secs(5)).with_total_delay(Some(within));
        Ok(connected.retry(waits).when(|error| !error.rejected()).await?)
    }

    fn request(&self, method: Method, path: &[&str]) -> Result<RequestBuilder, ProviderError> {
        self.client.request(method, ["accounts", &self.account, "cfd_tunnel"].into_iter().chain(path.iter().copied()))
    }

    async fn natives(&self, name: Option<&str>) -> Result<Vec<Native>, ProviderError> {
        let query = [("is_deleted", Some("false")), ("name", name)].into_iter().filter_map(|(field, value)| Some((field, value?))).collect::<Vec<_>>();
        self.client.list(|| Ok(self.request(Method::GET, &[])?.query(&query))).await
    }

    async fn configuration(&self, id: &str) -> Result<Versioned, ProviderError> { self.client.read(self.request(Method::GET, &[id, "configurations"])?).await }

    async fn observe(&self, native: Native) -> Result<Observation<Tunnel>, ProviderError> {
        let Native { id, name, config_src, remote_config, status, .. } = native;
        let is_managed = config_src.map_or(remote_config == Some(true), |source| source == MANAGED);
        let held = if is_managed { Some(self.configuration(&id).await?) } else { None };
        let revision = held.as_ref().map(|held| held.version.to_string());
        let routes = held.map(|held| held.config.unwrap_or_default().ingress.into_iter().filter(Ingress::matches_every_path).filter_map(|route| Some((route.host()?, route.service))).collect());
        let owner = name.strip_prefix("tunnel-").and_then(|mark| mark.parse().ok()).map(Owner::Request);
        let tunnel = Tunnel { status, hostname: format!("{id}.cfargotunnel.com"), routes };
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

    fn location(&self) -> &Location { const { &Location { region: None, zone: None } } }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.account.clone())) }

    async fn status(&self, _: &Operation) -> Result<Progress, ProviderError> { Ok(Progress::Finished) }
}

#[async_trait]
impl Supplier<Tunnel> for Tunnels {
    fn list(&self) -> Discovery<'_, Tunnel> {
        let natives = stream::once(self.natives(None)).map_ok(|natives| stream::iter(natives).map(|native| self.observe(native)).buffered(CONCURRENT_READS));
        natives.try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Tunnel>>, ProviderError> {
        let found = match lookup {
            Lookup::Id(id) => match self.client.read::<Native>(self.request(Method::GET, &[id])?).await {
                Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => None,
                found => Some(found?).filter(|found| found.deleted_at.is_none()),
            },
            Lookup::Owner(_) => {
                let name = lookup.name("tunnel");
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
        let name = Lookup::Owner(owner).name("tunnel");
        let created = self.client.write::<Native>(self.request(Method::POST, &[])?.json(&json!({ "name": name, "config_src": MANAGED }))).await?;
        Ok(Submission::new(created.id, None))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Tunnel>, change: &<Tunnel as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let Configuration { ingress, settings } = self.configuration(id).await?.config.unwrap_or_default();
        let config = Configuration { ingress: routed(id, ingress, change)?, settings };
        self.client.write::<Versioned>(self.request(Method::PUT, &[id, "configurations"])?.json(&json!({ "config": config }))).await.map(|_| None)
    }

    async fn delete(&self, found: &Observation<Tunnel>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let path = ["accounts", &self.account, "cfd_tunnel", &found.identity.id];
        self.client.delete(path.into_iter().chain(["connections"])).await?;
        self.client.delete(path).await.map(|()| None)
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
    version: u64,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    hostname: Option<String>,
    service: String,
    #[serde(flatten)]
    options: Map<String, Value>,
}

impl Ingress {
    fn host(&self) -> Option<String> { self.hostname.as_deref().map(hostname) }

    fn matches_every_path(&self) -> bool { self.options.get("path").is_none_or(Value::is_null) }

    fn is_fallback(&self) -> bool { self.hostname.as_deref().is_none_or(|name| name.starts_with("*.")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn routed(tunnel: &str, held: Vec<Ingress>, change: &BTreeMap<String, Option<Url>>) -> Result<Vec<Ingress>, ProviderError> {
    let wanted = change.iter().map(|(host, origin)| (hostname(host), origin.as_ref().map(service))).collect::<BTreeMap<_, _>>();
    let present = held.iter().filter(|route| route.matches_every_path()).filter_map(Ingress::host).filter(|host| wanted.contains_key(host)).counts();
    let twice = present.iter().find(|(_, count)| **count > 1);
    twice.map_or(Ok(()), |(host, _)| Err(PROVIDER.refuse(format_args!("{host} in tunnel {tunnel}"), Refusal::State("the tunnel routes the hostname more than once"))))?;
    let kept = held.into_iter().filter_map(|route| match route.host().filter(|_| route.matches_every_path()).and_then(|host| wanted.get(&host)) {
        Some(origin) => origin.clone().map(|service| Ingress { service, ..route }),
        None => Some(route),
    });
    let added = wanted.iter().filter(|(host, _)| !present.contains_key(*host));
    let added = added.filter_map(|(host, origin)| Some(Ingress { hostname: Some(host.clone()), service: origin.clone()?, options: Map::new() }));
    let (wildcards, exact) = added.partition::<Vec<_>, _>(Ingress::is_fallback);
    let mut routes = kept.collect::<Vec<_>>();
    let tail = routes.split_off(routes.iter().position(Ingress::is_fallback).unwrap_or(routes.len()));
    let answers = tail.last().is_some_and(|route| route.hostname.is_none() && route.matches_every_path());
    let last = (!answers).then(|| Ingress { hostname: None, service: "http_status:404".to_owned(), options: Map::new() });
    let breadth = |route: &Ingress| Reverse(route.hostname.as_ref().map(String::len));
    let fallbacks = tail.into_iter().merge_by(wildcards.into_iter().sorted_by_key(breadth), |earlier, new| breadth(earlier) <= breadth(new));
    Ok(routes.into_iter().chain(exact).chain(fallbacks).chain(last).collect())
}
