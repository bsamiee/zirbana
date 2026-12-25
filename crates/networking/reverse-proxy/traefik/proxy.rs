use core::iter;
use core::net::SocketAddr;
use core::time::Duration;
use std::collections::BTreeSet;

use async_trait::async_trait;
use backon::{BackoffBuilder, ExponentialBuilder, RetryableWithContext};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_path_to_error::Track;
use tokio::time::{Instant, timeout};

use super::configuration::{LoadBalancer, Server, Service};
use super::runtime::LoadedConfiguration;
use super::{Administration, FILE_PROVIDER, Routes};
use crate::routes::RouteError;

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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rejection {
    provider_name: String,
    error: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Switch {
    #[must_use]
    pub fn reversed(&self, routes: &Routes) -> Self {
        let retired = &canonical(routes.upstreams()) - &canonical(self.previous.upstreams());
        Self { file: self.file.clone(), previous: routes.clone(), retired }
    }
}

impl<H: Host> Proxy<H> {
    // --- [OBSERVATION]

    pub async fn loaded(&self) -> Result<LoadedConfiguration, H::Error> { Ok(decode(&self.host.get(&self.administration.configuration_url()).await?)?) }

    pub async fn answering(&self, within: Duration) -> Result<LoadedConfiguration, H::Error> {
        let url = self.administration.configuration_url();
        let Ok(loaded) = self.until(within, async || self.host.get(&url).await, |answer: Vec<u8>| Ok(Ok::<_, !>(decode(&answer)?))).await?;
        Ok(loaded)
    }

    pub async fn installed(&self, file: &str) -> Result<Option<Routes>, H::Error> {
        let held = self.host.read(&self.path(file)).await?.map(|held| Routes::read(&held)).transpose()?;
        Ok(held.map(|mut routes| {
            routes.services.remove(&document(file));
            routes
        }))
    }

    // --- [FILES]

    pub async fn install(&self, file: &str, routes: &Routes, within: Duration) -> Result<(), H::Error> {
        let (path, url) = (self.path(file), self.administration.configuration_url());
        let (revision, contents) = (*routes != Routes::default()).then(|| marked(file, routes)).transpose()?.unzip();
        if self.host.read(&path).await? != contents {
            self.host.write(&path, contents.as_deref()).await?;
        }
        let judge = |answer: Vec<u8>| {
            let loaded: LoadedConfiguration = decode(&answer)?;
            Ok(if loaded.revision(&document(file)) == revision.as_deref() {
                let faults = loaded.faults(routes).collect::<Vec<_>>();
                faults.is_empty().ok_or(Some(faults))
            } else {
                Err(None)
            })
        };
        match self.until(within, async || self.host.get(&url).await, judge).await? {
            Ok(()) => Ok(()),
            Err(faults) => {
                let reasons = match faults {
                    Some(faults) => faults,
                    None => vec![self.rejection().await],
                };
                Err(RouteError::Unloaded { file: path, reasons }.into())
            }
        }
    }

    async fn rejection(&self) -> String {
        let log = self.host.log().await.unwrap_or_default();
        let mut lines = log.rsplit(|byte| *byte == b'\n').filter_map(|line| decode::<Rejection>(line).ok());
        let refused = lines.find(|line| FILE_PROVIDER.strip_prefix('@') == Some(line.provider_name.as_str()));
        let error = refused.map_or_else(|| format!("its log names the file in {} that is invalid", self.directory), |line| line.error);
        format!("it keeps its earlier configuration while one file in the folder is invalid: {error}")
    }

    pub(super) fn path(&self, file: &str) -> String { format!("{}/{}", self.directory, document(file)) }

    // --- [ROUTES]

    pub async fn prepare(&self, file: &str, routes: &Routes, unfinished: Option<&Switch>) -> Result<Switch, H::Error> {
        let (installed, loaded) = (self.installed(file).await?.unwrap_or_default(), self.loaded().await?);
        let live = loaded.upstreams_of(iter::chain(installed.routers.keys(), routes.routers.keys()));
        let earlier = unfinished.into_iter().flat_map(|change| &change.retired).copied();
        let retired = &canonical(installed.upstreams().chain(live).chain(earlier)) - &canonical(routes.upstreams());
        let previous = unfinished.map_or(installed, |change| change.previous.clone());
        Ok(Switch { file: file.to_owned(), previous, retired })
    }

    pub async fn switch(&self, change: &Switch, routes: &Routes, within: Duration) -> Result<(), H::Error> { self.install(&change.file, routes, within).await }

    pub async fn restore(&self, change: &Switch, within: Duration) -> Result<(), H::Error> { self.install(&change.file, &change.previous, within).await }

    pub async fn drain(&self, change: &Switch, within: Duration) -> Result<Drain, H::Error> {
        let url = self.administration.configuration_url();
        let look = async || {
            let answer = self.host.get(&url).await?;
            Ok::<_, H::Error>((answer, self.host.peers().await?))
        };
        let judge = |(answer, peers): (Vec<u8>, BTreeSet<SocketAddr>)| {
            let routed = &change.retired & &canonical(decode::<LoadedConfiguration>(&answer)?.upstreams());
            let connected = &(&change.retired - &routed) & &canonical(peers);
            let is_over = connected.is_empty();
            let drain = Drain { routed, connected };
            Ok(if is_over { Ok(drain) } else { Err(drain) })
        };
        let (Ok(drain) | Err(drain)) = self.until(within, look, judge).await?;
        Ok(drain)
    }

    pub async fn hand_over(&self, change: &Switch, routes: &Routes, loads_within: Duration, drains_within: Duration) -> Result<Drain, HandOverError<H::Error>> {
        match self.switch(change, routes, loads_within).await {
            Ok(()) => self.drain(change, drains_within).await.map_err(HandOverError::Unobserved),
            Err(failure) => match self.restore(change, loads_within).await {
                Ok(()) => Err(HandOverError::Returned { failure, drain: self.drain(&change.reversed(routes), drains_within).await }),
                Err(restoring) => Err(HandOverError::Unrestored { failure, restoring }),
            },
        }
    }

    // --- [WAITING]

    pub(super) async fn until<S, T, W>(
        &self,
        within: Duration,
        look: impl AsyncFn() -> Result<S, H::Error>,
        judge: impl Fn(S) -> Result<Result<T, W>, RouteError>,
    ) -> Result<Result<T, W>, H::Error> {
        let started = Instant::now();
        let longest = (within / 4).clamp(Duration::from_millis(250), Duration::from_secs(5));
        let attempt = async |last: Option<Result<W, H::Error>>| match timeout(longest, look()).await {
            Err(_) => (last, Err(())),
            Ok(Err(error)) => (Some(Err(error)), Err(())),
            Ok(Ok(seen)) => match judge(seen) {
                Ok(Err(pending)) => (Some(Ok(pending)), Err(())),
                Ok(Ok(found)) => (None, Ok(Ok(found))),
                Err(error) => (None, Ok(Err(error))),
            },
        };
        let waits = ExponentialBuilder::default().with_min_delay(Duration::from_millis(50)).with_max_delay(Duration::from_secs(1)).without_max_times();
        let waits = waits.build().map_while(|wait| Some(wait.min(within.saturating_sub(started.elapsed()))).filter(|wait| !wait.is_zero()));
        match attempt.retry(waits).context(None).await {
            (_, Ok(found)) => Ok(Ok(found?)),
            (Some(last), Err(())) => last.map(Err),
            (None, Err(())) => Err(RouteError::Unanswered { within }.into()),
        }
    }
}

fn marked(file: &str, routes: &Routes) -> Result<(String, Vec<u8>), RouteError> {
    let revision = hex::encode(hmac_sha256::Hash::hash(&routes.render()?));
    let mark = Service { load_balancer: LoadBalancer { servers: vec![Server { url: revision.clone() }], servers_transport: None } };
    let services = routes.services.clone().into_iter().chain([(document(file), mark)]).collect();
    let contents = Routes { services, ..routes.clone() }.render()?;
    Ok((revision, contents))
}

fn document(file: &str) -> String { format!("{file}.toml") }

pub(super) fn decode<T: DeserializeOwned>(answer: &[u8]) -> Result<T, RouteError> {
    let mut json = serde_json::Deserializer::from_slice(answer);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    Ok(value)
}

fn canonical(sockets: impl IntoIterator<Item = SocketAddr>) -> BTreeSet<SocketAddr> { sockets.into_iter().map(|socket| SocketAddr::new(socket.ip().to_canonical(), socket.port())).collect() }
