use core::net::SocketAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use backon::{BackoffBuilder, ExponentialBuilder};
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep, timeout_at};

use super::certificates::Certificate;
use super::configuration::{Http, Router};
use super::runtime::LoadedConfiguration;
use super::{Administration, Routes, router_prefix};
use crate::routes::RouteError;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Host: Send + Sync {
    type Error: From<RouteError> + Send;

    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, Self::Error>;

    async fn write(&self, path: &str, contents: Option<&[u8]>) -> Result<(), Self::Error>;

    async fn get(&self, url: &str) -> Result<Vec<u8>, Self::Error>;

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, Self::Error>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Switch {
    pub hostname: String,
    pub previous: Option<String>,
    pub retired: BTreeSet<SocketAddr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Drain {
    Disconnected,
    Deadline,
}

#[derive(Debug, Clone)]
pub struct Proxy<H> {
    pub host: H,
    pub administration: Administration,
    pub directory: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<H: Host> Proxy<H> {
    // --- [OBSERVATION]

    pub async fn loaded(&self) -> Result<LoadedConfiguration, H::Error> { self.query(&self.administration.configuration_url()).await }

    pub async fn installed(&self, file: &str) -> Result<Option<Http>, H::Error> {
        let held = self.host.read(&self.path(file)).await?;
        Ok(held.map(|held| Http::read(&held)).transpose()?)
    }

    pub async fn certificates(&self, names: &BTreeSet<String>, within: Duration) -> Result<Option<BTreeMap<String, String>>, H::Error> {
        let covering = async || {
            let held = self.query::<Vec<Certificate>>(&self.administration.certificates_url()).await?;
            Ok(Certificate::cover(held, names.iter().map(String::as_str), Timestamp::now()))
        };
        self.until(within, covering).await
    }

    // --- [FILES]

    pub async fn install(&self, file: &str, configuration: &Http, owns: impl Fn(&str, &Router) -> bool, within: Duration) -> Result<(), H::Error> {
        let (path, wanted) = (self.path(file), (*configuration != Http::default()).then(|| configuration.render()).transpose()?);
        if self.host.read(&path).await? != wanted {
            self.host.write(&path, wanted.as_deref()).await?;
        }
        let loaded = self.until(within, async || Ok(self.loaded().await?.has(configuration, &owns).then_some(()))).await?;
        loaded.ok_or_else(|| RouteError::Unloaded(path).into())
    }

    // --- [ROUTES]

    pub async fn prepare(&self, hostname: &str, routes: &Routes) -> Result<Switch, H::Error> {
        let previous = self.host.read(&self.path(hostname)).await?.map(|held| String::from_utf8_lossy(&held).into_owned());
        let loaded = self.loaded().await?;
        let canonical = |upstream: SocketAddr| SocketAddr::new(upstream.ip().to_canonical(), upstream.port());
        let upstreams = |is_retiring: bool| loaded.upstreams_of(move |id, router| serves(hostname, id, router) == is_retiring).map(canonical);
        let kept = upstreams(false).chain(routes.upstreams().map(canonical)).collect::<BTreeSet<_>>();
        Ok(Switch { hostname: hostname.to_owned(), previous, retired: upstreams(true).filter(|upstream| !kept.contains(upstream)).collect() })
    }

    pub async fn switch(&self, change: &Switch, routes: &Routes, within: Duration) -> Result<(), H::Error> {
        self.install(&change.hostname, &routes.0, |id, router| serves(&change.hostname, id, router), within).await
    }

    pub async fn restore(&self, change: &Switch, within: Duration) -> Result<(), H::Error> {
        let previous = change.previous.as_deref().map_or_else(|| Ok(Http::default()), |held| Http::read(held.as_bytes()))?;
        self.install(&change.hostname, &previous, |id, router| serves(&change.hostname, id, router), within).await
    }

    pub async fn drain(&self, change: &Switch, within: Duration) -> Result<Drain, H::Error> {
        let disconnected = self.until(within, async || Ok(change.retired.is_disjoint(&self.host.peers().await?).then_some(()))).await?;
        Ok(disconnected.map_or(Drain::Deadline, |()| Drain::Disconnected))
    }

    fn path(&self, file: &str) -> String { format!("{}/{file}.toml", self.directory) }

    async fn query<T>(&self, url: &str) -> Result<T, H::Error>
    where T: DeserializeOwned {
        let answer = self.host.get(url).await?;
        Ok(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&answer)).map_err(RouteError::from)?)
    }

    async fn until<T>(&self, within: Duration, observe: impl AsyncFn() -> Result<Option<T>, H::Error>) -> Result<Option<T>, H::Error> {
        let deadline = Instant::now() + within;
        let mut pauses = ExponentialBuilder::default().with_min_delay(Duration::from_millis(50)).with_max_delay(Duration::from_secs(1)).without_max_times().build();
        let mut failure = None;
        loop {
            match timeout_at(deadline.max(Instant::now() + Duration::from_secs(1)), observe()).await {
                Ok(Ok(Some(found))) => return Ok(Some(found)),
                Ok(Ok(None)) => failure = None,
                Ok(Err(error)) => failure = Some(error),
                Err(_) => {}
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return failure.map_or(Ok(None), Err);
            }
            sleep(pauses.next().unwrap_or_default().min(remaining)).await;
        }
    }
}

fn serves(hostname: &str, id: &str, router: &Router) -> bool { router.entry_points.iter().any(|entry_point| id.starts_with(&router_prefix(entry_point, hostname))) }
