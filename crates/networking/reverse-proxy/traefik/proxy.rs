use core::iter;
use core::net::SocketAddr;
use core::time::Duration;
use std::collections::BTreeSet;

use async_trait::async_trait;
use backon::{BackoffBuilder, ExponentialBuilder};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_path_to_error::Track;
use tokio::time::{Instant, sleep, timeout};

use super::runtime::{Fault, LoadedConfiguration, document, marked};
use super::{Administration, FILE_PROVIDER, Routes};
use crate::routes::RouteError;

// --- [VALUES] --------------------------------------------------------------------------

const ANSWERS_WITHIN: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Host: Send + Sync {
    type Error: From<RouteError> + Send;

    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, Self::Error>;

    async fn write(&self, path: &str, contents: Option<&[u8]>) -> Result<(), Self::Error>;

    async fn get(&self, url: &str) -> Result<Vec<u8>, Self::Error>;

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, Self::Error>;

    async fn log(&self) -> Result<Vec<u8>, Self::Error>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Switch {
    pub file: String,
    pub previous: Routes,
    pub retired: BTreeSet<SocketAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drain {
    pub routed: BTreeSet<SocketAddr>,
    pub connected: BTreeSet<SocketAddr>,
}

#[derive(Debug, thiserror::Error)]
pub enum HandOverError<E> {
    #[error("the new routes did not load, and the previous routes serve")]
    Returned {
        #[source]
        failure: E,
        drain: Result<Drain, E>,
    },
    #[error("the new routes did not load, and the previous routes did not return: {restoring}")]
    Unrestored {
        #[source]
        failure: E,
        restoring: E,
    },
    #[error("the new routes serve, and the connections to the previous backends are unknown")]
    Unobserved(#[source] E),
}

#[derive(Debug, Clone)]
pub struct Proxy<H> {
    pub host: H,
    pub administration: Administration,
    pub directory: String,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct LogEntry {
    level: String,
    provider_name: String,
    pub router_name: String,
    error: Option<String>,
    message: String,
}

impl LogEntry {
    pub(super) fn reason(self) -> String { self.error.unwrap_or(self.message) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<H: Host> Proxy<H> {
    // --- [OBSERVATION]

    pub async fn loaded(&self) -> Result<LoadedConfiguration, H::Error> { Ok(decode(&self.host.get(&self.administration.configuration_url()).await?)?) }

    pub async fn answering(&self, within: Duration) -> Result<LoadedConfiguration, H::Error> { until(within, async || self.loaded().await, |_| true).await }

    pub async fn installed(&self, file: &str) -> Result<Option<Routes>, H::Error> {
        let held = self.host.read(&self.path(file)).await?.map(|held| Routes::read(&held)).transpose()?;
        Ok(held.map(|mut routes| {
            routes.services.remove(&document(file));
            routes
        }))
    }

    pub(super) async fn logged_errors(&self) -> Vec<LogEntry> {
        let log = self.host.log().await.unwrap_or_default();
        let entries = log.split(|byte| *byte == b'\n').filter_map(|line| LogEntry::deserialize(decode::<Value>(line).ok()?).ok());
        entries.filter(|entry| entry.level == "error").collect()
    }

    // --- [FILES]

    pub async fn install(&self, file: &str, routes: &Routes, within: Duration) -> Result<LoadedConfiguration, H::Error> {
        let path = self.path(file);
        self.host.write(&path, marked(file, routes)?.as_deref()).await?;
        let is_final = |faults: Vec<Fault>| faults.is_empty() || faults.iter().any(|fault| matches!(fault, Fault::Refused(_)));
        let loaded = until(within, async || self.loaded().await, |loaded| loaded.faults(file, routes).is_some_and(is_final)).await?;
        let reasons = match loaded.faults(file, routes) {
            Some(faults) => faults.into_iter().map(|(Fault::Refused(reason) | Fault::Displaced(reason))| reason).collect(),
            None => vec![self.rejection().await],
        };
        reasons.is_empty().ok_or(RouteError::Unloaded { file: path, reasons })?;
        Ok(loaded)
    }

    async fn rejection(&self) -> String {
        let refused = self.logged_errors().await.into_iter().rfind(|entry| FILE_PROVIDER.strip_prefix('@') == Some(entry.provider_name.as_str()));
        let error = refused.map_or_else(|| format!("its log names the file in {} that is invalid", self.directory), LogEntry::reason);
        format!("it keeps its earlier configuration while one file in the folder is invalid: {error}")
    }

    pub(super) fn path(&self, file: &str) -> String { format!("{}/{}", self.directory, document(file)) }

    // --- [ROUTES]

    pub async fn prepare(&self, file: &str, routes: &Routes, loaded: &LoadedConfiguration, unfinished: Option<&Switch>) -> Result<Switch, H::Error> {
        let installed = self.installed(file).await?.unwrap_or_default();
        let live = loaded.upstreams_of(iter::chain(installed.routers.keys(), routes.routers.keys()));
        let earlier = unfinished.into_iter().flat_map(|change| &change.retired).copied();
        let retired = &canonical(installed.upstreams().chain(live).chain(earlier)) - &canonical(routes.upstreams());
        let previous = unfinished.map_or(installed, |change| change.previous.clone());
        Ok(Switch { file: file.to_owned(), previous, retired })
    }

    pub async fn switch(&self, change: &Switch, routes: &Routes, within: Duration) -> Result<LoadedConfiguration, H::Error> { self.install(&change.file, routes, within).await }

    pub async fn restore(&self, change: &Switch, within: Duration) -> Result<LoadedConfiguration, H::Error> { self.install(&change.file, &change.previous, within).await }

    pub async fn drain(&self, retired: &BTreeSet<SocketAddr>, loaded: &LoadedConfiguration, within: Duration) -> Result<Drain, H::Error> {
        let routed = retired & &canonical(loaded.upstreams());
        let connected = match retired - &routed {
            none if none.is_empty() => none,
            leaving => until(within, async || self.host.peers().await.map(|peers| &leaving & &canonical(peers)), BTreeSet::is_empty).await?,
        };
        Ok(Drain { routed, connected })
    }

    pub async fn hand_over(&self, change: &Switch, routes: &Routes, loads_within: Duration, drains_within: Duration) -> Result<Drain, HandOverError<H::Error>> {
        match self.switch(change, routes, loads_within).await {
            Ok(loaded) => self.drain(&change.retired, &loaded, drains_within).await.map_err(HandOverError::Unobserved),
            Err(failure) => match self.restore(change, loads_within).await {
                Ok(loaded) => {
                    let withdrawn = &canonical(routes.upstreams()) - &canonical(change.previous.upstreams());
                    Err(HandOverError::Returned { failure, drain: self.drain(&withdrawn, &loaded, drains_within).await })
                }
                Err(restoring) => Err(HandOverError::Unrestored { failure, restoring }),
            },
        }
    }
}

// --- [WAITING]

pub(super) async fn until<T, E: From<RouteError>>(within: Duration, look: impl AsyncFn() -> Result<T, E>, is_settled: impl Fn(&T) -> bool) -> Result<T, E> {
    let started = Instant::now();
    let longest = (within / 100).clamp(Duration::from_secs(1), Duration::from_secs(5));
    let mut waits = ExponentialBuilder::default().with_min_delay(Duration::from_millis(50)).with_max_delay(longest).without_max_times().build();
    loop {
        let last = timeout(ANSWERS_WITHIN, look()).await.unwrap_or_else(|_| Err(RouteError::Unanswered { within: ANSWERS_WITHIN }.into()));
        let left = within.saturating_sub(started.elapsed());
        if left.is_zero() || last.as_ref().is_ok_and(&is_settled) {
            return last;
        }
        sleep(waits.next().unwrap_or(longest).min(left)).await;
    }
}

// --- [ANSWERS]

pub(super) fn decode<T: DeserializeOwned>(answer: &[u8]) -> Result<T, RouteError> {
    let mut json = serde_json::Deserializer::from_slice(answer);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    Ok(value)
}

fn canonical(sockets: impl IntoIterator<Item = SocketAddr>) -> BTreeSet<SocketAddr> { sockets.into_iter().map(|socket| SocketAddr::new(socket.ip().to_canonical(), socket.port())).collect() }
