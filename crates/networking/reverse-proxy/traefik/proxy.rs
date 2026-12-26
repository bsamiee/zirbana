use core::{iter, net::SocketAddr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use backon::{BackoffBuilder, ExponentialBuilder};
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::time::{Instant, sleep, timeout};

use super::configuration::{Endpoint, decode};
use super::runtime::{ConfigurationIssue, LoadedConfiguration, configuration_file, render_revision, revision_service};
use super::{Administration, RouteError, Routes};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Host: Send + Sync {
    type Error: From<RouteError> + Send;

    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, Self::Error>;

    async fn write(&self, path: &str, contents: Option<&[u8]>) -> Result<(), Self::Error>;

    async fn get(&self, url: &str) -> Result<Vec<u8>, Self::Error>;

    async fn resolve(&self, host: &str, port: NonZero<u16>) -> Result<BTreeSet<SocketAddr>, Self::Error> {
        tokio::net::lookup_host((host, port.get())).await.map(Iterator::collect).map_err(|source| RouteError::Resolve { host: host.to_owned(), source }.into())
    }

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, Self::Error>;

    async fn log(&self) -> Result<Vec<u8>, Self::Error>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Switch {
    pub file: String,
    pub previous: Routes,
    pub retired: BTreeSet<SocketAddr>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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

impl<H: Host> Proxy<H> {
    // --- [OBSERVATION]

    pub(super) async fn get_json<T: DeserializeOwned>(&self, endpoint: &str) -> Result<T, H::Error> {
        decode(&self.host.get(&format!("http://{}/api/{endpoint}", self.administration.address())).await?).map_err(Into::into)
    }

    pub async fn loaded(&self) -> Result<LoadedConfiguration, H::Error> { self.get_json("rawdata").await }

    pub async fn metrics(&self) -> Result<Vec<u8>, H::Error> { self.host.get(&format!("http://{}/metrics", self.administration.address())).await }

    pub async fn addresses(&self, endpoints: impl IntoIterator<Item = Endpoint>) -> Result<BTreeSet<SocketAddr>, H::Error> {
        let (mut addresses, names): (BTreeSet<_>, BTreeSet<_>) = endpoints.into_iter().partition_map(|endpoint| match endpoint {
            Endpoint::Socket(socket) => Either::Left(canonical_address(socket)),
            Endpoint::Name { host, port } => Either::Right((host, port)),
        });
        for (host, port) in names {
            addresses.extend(self.host.resolve(&host, port).await?.into_iter().map(canonical_address));
        }
        Ok(addresses)
    }

    pub async fn answering(&self, within: Duration) -> Result<LoadedConfiguration, H::Error> { poll_until(within, async || self.loaded().await, |_| true).await }

    pub async fn installed(&self, file: &str) -> Result<Option<Routes>, H::Error> {
        self.host
            .read(&self.path(file))
            .await?
            .map(|contents| {
                let mut routes = Routes::read(&contents)?;
                drop(routes.services.remove(&configuration_file(file)));
                Ok(routes)
            })
            .transpose()
    }

    pub async fn is_current(&self, file: &str, routes: &Routes, loaded: &LoadedConfiguration) -> Result<bool, H::Error> {
        let revision = revision_service(routes)?;
        Ok(loaded.issues(file, routes, revision.as_ref()).is_some_and(|issues| issues.is_empty()) && self.host.read(&self.path(file)).await? == render_revision(file, routes, revision)?)
    }

    pub(super) async fn logged_errors(&self, field: &str, matches: impl Fn(&str) -> bool) -> Vec<String> {
        let log = self.host.log().await.unwrap_or_default();
        let latest = log.split(|byte| *byte == b'\n').filter_map(|line| {
            let entry = decode::<Value>(line).ok()?;
            let text = |key: &str| entry.get(key)?.as_str();
            let value = text(field).filter(|value| text("level") == Some("error") && matches(value))?;
            Some((value.to_owned(), text("error").or_else(|| text("message")).unwrap_or_default().to_owned()))
        });
        latest.collect::<BTreeMap<_, _>>().into_values().collect()
    }

    // --- [FILES]

    pub async fn install(&self, file: &str, routes: &Routes, within: Duration) -> Result<LoadedConfiguration, H::Error> {
        let path = self.path(file);
        let revision = revision_service(routes)?;
        self.host.write(&path, render_revision(file, routes, revision.clone())?.as_deref()).await?;
        let is_final = |issues: &[ConfigurationIssue]| issues.is_empty() || issues.iter().any(|issue| matches!(issue, ConfigurationIssue::Rejected(_)));
        let observe = async || self.loaded().await.map(|loaded| (loaded.issues(file, routes, revision.as_ref()), loaded));
        let (issues, loaded) = poll_until(within, observe, |(issues, _)| issues.as_deref().is_some_and(is_final)).await?;
        let reasons = match issues {
            Some(issues) => issues
                .into_iter()
                .map(|issue| match issue {
                    ConfigurationIssue::Rejected(reason) | ConfigurationIssue::Pending(reason) => reason,
                })
                .collect(),
            None => {
                let rejected = self.logged_errors("providerName", |provider| provider == "file").await.pop();
                let error = rejected.unwrap_or_else(|| format!("its log names the file in {} that is invalid", self.directory));
                vec![format!("it keeps its earlier configuration while one file in the folder is invalid: {error}")]
            }
        };
        reasons.is_empty().ok_or(RouteError::Unloaded { file: path, reasons })?;
        Ok(loaded)
    }

    pub(super) fn path(&self, file: &str) -> String { format!("{}/{}", self.directory, configuration_file(file)) }

    // --- [ROUTES]

    async fn retired(&self, previous: impl IntoIterator<Item = Endpoint>, routes: &Routes) -> Result<BTreeSet<SocketAddr>, H::Error> {
        let active = routes.endpoints().collect::<BTreeSet<_>>();
        let mut leaving = previous.into_iter().filter(|endpoint| !active.contains(endpoint)).peekable();
        match leaving.peek() {
            None => Ok(BTreeSet::new()),
            Some(_) => {
                let (held, next) = tokio::join!(self.addresses(leaving), self.addresses(active.iter().cloned()));
                Ok(&held? - &next?)
            }
        }
    }

    pub async fn prepare(&self, file: &str, routes: &Routes, loaded: &LoadedConfiguration, unfinished: Option<&Switch>) -> Result<Switch, H::Error> {
        let installed = self.installed(file).await?.unwrap_or_default();
        let unfinished = unfinished.filter(|change| change.file == file);
        let names = iter::chain(installed.routers.keys(), routes.routers.keys()).chain(unfinished.into_iter().flat_map(|change| change.previous.routers.keys()));
        let live = loaded.endpoints_of(names);
        let earlier = unfinished.into_iter().flat_map(|change| change.retired.iter().copied().map(Endpoint::Socket).chain(change.previous.endpoints()));
        let retired = self.retired(installed.endpoints().chain(live).chain(earlier), routes).await?;
        let previous = unfinished.map_or_else(|| loaded.previous(file, installed, routes), |change| change.previous.clone());
        Ok(Switch { file: file.to_owned(), previous, retired })
    }

    pub async fn restore(&self, change: &Switch, within: Duration) -> Result<LoadedConfiguration, H::Error> { self.install(&change.file, &change.previous, within).await }

    pub async fn drain(&self, retired: &BTreeSet<SocketAddr>, loaded: &LoadedConfiguration, within: Duration) -> Result<Drain, H::Error> {
        let ports = retired.iter().map(SocketAddr::port).collect::<BTreeSet<_>>();
        let in_use = async |configuration: &LoadedConfiguration| {
            let relevant = configuration.endpoints().filter(|endpoint| ports.contains(&endpoint.port()));
            Ok::<_, H::Error>(retired & &self.addresses(relevant).await?)
        };
        let observed = match ports.len() {
            0 => BTreeSet::new(),
            _ => in_use(loaded).await?,
        };
        match retired - &observed {
            none if none.is_empty() => Ok(Drain { routed: observed, connected: none }),
            leaving => {
                let peers = async || self.host.peers().await.map(|peers| peers.into_iter().map(canonical_address).filter(|peer| leaving.contains(peer)).collect());
                let active = poll_until(within, peers, BTreeSet::is_empty).await?;
                let routed = &observed | &in_use(&self.answering(Duration::ZERO).await?).await?;
                let connected = &active - &routed;
                Ok(Drain { routed, connected })
            }
        }
    }

    pub async fn hand_over(&self, change: &Switch, routes: &Routes, loads_within: Duration, drains_within: Duration) -> Result<Drain, HandOverError<H::Error>> {
        match self.install(&change.file, routes, loads_within).await {
            Ok(loaded) => self.drain(&change.retired, &loaded, drains_within).await.map_err(HandOverError::Unobserved),
            Err(failure) => match self.restore(change, loads_within).await {
                Ok(loaded) => {
                    let drain = async {
                        let candidates = routes.endpoints().chain(change.retired.iter().copied().map(Endpoint::Socket));
                        let withdrawn = self.retired(candidates, &change.previous).await?;
                        self.drain(&withdrawn, &loaded, drains_within).await
                    };
                    Err(HandOverError::Returned { failure, drain: drain.await })
                }
                Err(restoring) => Err(HandOverError::Unrestored { failure, restoring }),
            },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [POLLING]

pub(super) async fn poll_until<T, E: From<RouteError>>(within: Duration, observe: impl AsyncFn() -> Result<T, E>, is_settled: impl Fn(&T) -> bool) -> Result<T, E> {
    let (started, request_timeout) = (Instant::now(), Duration::from_secs(30));
    let longest = (within / 100).clamp(Duration::from_secs(1), Duration::from_secs(5));
    let mut waits = ExponentialBuilder::default().with_min_delay(Duration::from_millis(50)).with_max_delay(longest).without_max_times().build();
    loop {
        let last = timeout(request_timeout, observe()).await.unwrap_or_else(|_| Err(RouteError::Unanswered { within: request_timeout }.into()));
        let left = within.saturating_sub(started.elapsed());
        match last {
            last if left.is_zero() || last.as_ref().is_ok_and(&is_settled) => break last,
            _ => sleep(waits.next().unwrap_or(longest).min(left)).await,
        }
    }
}

// --- [ADDRESSES]

const fn canonical_address(socket: SocketAddr) -> SocketAddr { SocketAddr::new(socket.ip().to_canonical(), socket.port()) }
