use core::net::SocketAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use backon::{ExponentialBuilder, Retryable};
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout_at};

use super::certificates::Certificate;
use super::configuration::Router;
use super::runtime::LoadedConfiguration;
use super::{Administration, Routes};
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
    pub file: String,
    pub previous: Routes,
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

impl Switch {
    fn owns(&self, routes: &Routes) -> impl Fn(&str, &Router) -> bool { |id, _| self.previous.routers.contains_key(id) || routes.routers.contains_key(id) }
}

impl<H: Host> Proxy<H> {
    // --- [OBSERVATION]

    pub async fn loaded(&self) -> Result<LoadedConfiguration, H::Error> { self.query(&self.administration.configuration_url()).await }

    pub async fn answering(&self, within: Duration) -> Result<Option<LoadedConfiguration>, H::Error> { self.until(within, async || Ok(self.loaded().await.ok())).await }

    pub async fn installed(&self, file: &str) -> Result<Option<Routes>, H::Error> {
        let held = self.host.read(&self.path(file)).await?;
        Ok(held.map(|held| Routes::read(&held)).transpose()?)
    }

    pub async fn certificates(&self, names: &BTreeSet<String>, within: Duration) -> Result<Option<BTreeMap<String, String>>, H::Error> {
        let covering = async || {
            let held = self.query::<Vec<Certificate>>(&self.administration.certificates_url()).await?;
            Ok(Certificate::cover(held, names.iter().map(String::as_str), Timestamp::now()))
        };
        self.until(within, covering).await
    }

    // --- [FILES]

    pub async fn install(&self, file: &str, configuration: &Routes, owns: impl Fn(&str, &Router) -> bool, within: Duration) -> Result<(), H::Error> {
        let (path, wanted) = (self.path(file), (*configuration != Routes::default()).then(|| configuration.render()).transpose()?);
        if self.host.read(&path).await? != wanted {
            self.host.write(&path, wanted.as_deref()).await?;
        }
        let loaded = self.until(within, async || Ok(self.loaded().await?.has(configuration, &owns).then_some(()))).await?;
        loaded.ok_or_else(|| RouteError::Unloaded(path).into())
    }

    // --- [ROUTES]

    pub async fn prepare(&self, file: &str, routes: &Routes) -> Result<Switch, H::Error> {
        let (previous, loaded) = (self.installed(file).await?.unwrap_or_default(), self.loaded().await?);
        let canonical = |upstream: SocketAddr| SocketAddr::new(upstream.ip().to_canonical(), upstream.port());
        let upstreams = |is_retiring: bool| loaded.upstreams_of(|id, _| previous.routers.contains_key(id) == is_retiring).map(canonical).collect::<BTreeSet<_>>();
        let kept = upstreams(false).into_iter().chain(routes.upstreams().map(canonical)).collect();
        let retired = &upstreams(true) - &kept;
        Ok(Switch { file: file.to_owned(), previous, retired })
    }

    pub async fn switch(&self, change: &Switch, routes: &Routes, within: Duration) -> Result<(), H::Error> { self.install(&change.file, routes, change.owns(routes), within).await }

    pub async fn restore(&self, change: &Switch, routes: &Routes, within: Duration) -> Result<(), H::Error> { self.install(&change.file, &change.previous, change.owns(routes), within).await }

    pub async fn drain(&self, change: &Switch, within: Duration) -> Result<Drain, H::Error> {
        let disconnected = self.until(within, async || Ok(change.retired.is_disjoint(&self.host.peers().await?).then_some(()))).await?;
        Ok(disconnected.map_or(Drain::Deadline, |()| Drain::Disconnected))
    }

    pub async fn hand_over(&self, change: &Switch, routes: &Routes, loads_within: Duration, drains_within: Duration) -> Result<Drain, (H::Error, Option<H::Error>)> {
        if let Err(failure) = self.switch(change, routes, loads_within).await {
            return Err((failure, self.restore(change, routes, loads_within).await.err()));
        }
        Ok(self.drain(change, drains_within).await.unwrap_or(Drain::Deadline))
    }

    fn path(&self, file: &str) -> String { format!("{}/{file}.toml", self.directory) }

    async fn query<T>(&self, url: &str) -> Result<T, H::Error>
    where T: DeserializeOwned {
        let answer = self.host.get(url).await?;
        Ok(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&answer)).map_err(RouteError::from)?)
    }

    async fn until<T>(&self, within: Duration, observe: impl AsyncFn() -> Result<Option<T>, H::Error>) -> Result<Option<T>, H::Error> {
        let deadline = Instant::now() + within;
        let attempt = async || match timeout_at(deadline.max(Instant::now() + Duration::from_secs(1)), observe()).await {
            Ok(Ok(Some(found))) => Ok(found),
            Ok(Ok(None)) | Err(_) => Err(None),
            Ok(Err(error)) => Err(Some(error)),
        };
        let waits = ExponentialBuilder::default().with_min_delay(Duration::from_millis(50)).with_max_delay(Duration::from_secs(1)).without_max_times();
        let observed = attempt.retry(waits).adjust(|_, wait| wait.filter(|wait| Instant::now() + *wait < deadline)).await;
        observed.map_or_else(|failure| failure.map_or(Ok(None), Err), |found| Ok(Some(found)))
    }
}
