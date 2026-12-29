use core::fmt;
use core::net::{Ipv4Addr, SocketAddr};
use core::ops::RangeInclusive;
use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use backon::{BackoffBuilder, ExponentialBuilder};
use http::StatusCode;
use itertools::{Either, Itertools};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::time::{Instant, sleep, timeout};
#[cfg(feature = "docker")]
use zirbana_docker::DockerError;

use self::configuration::decode;
use self::runtime::ConfigurationIssue;

// --- [MODULES] -------------------------------------------------------------------------

mod certificates;
mod configuration;
#[cfg(feature = "docker")]
pub mod docker;
mod health;
mod routes;
mod runtime;
pub mod startup;
mod switch;
#[cfg(feature = "opentelemetry")]
mod traffic;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Administration {
    pub port: NonZero<u16> = NonZero::new(8080).unwrap(),
}

impl Administration {
    const ENTRY_POINT: &str = "traefik";

    fn address(self) -> SocketAddr { (Ipv4Addr::LOCALHOST, self.port.get()).into() }
}

#[async_trait]
pub trait Host: Send + Sync {
    type Error: From<RouteError> + Send;

    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, Self::Error>;

    async fn write(&self, files: &BTreeMap<String, Option<Vec<u8>>>) -> Result<(), Self::Error>;

    async fn get(&self, url: &str) -> Result<Vec<u8>, Self::Error>;

    async fn check(&self, requests: &[HealthRequest]) -> Result<Vec<Result<StatusCode, String>>, Self::Error>;

    async fn resolve(&self, host: &str, port: NonZero<u16>) -> Result<BTreeSet<SocketAddr>, Self::Error> {
        tokio::net::lookup_host((host, port.get())).await.map(Iterator::collect).map_err(|source| RouteError::Resolve { host: host.to_owned(), source }.into())
    }

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, Self::Error>;

    async fn log(&self) -> Result<Vec<u8>, Self::Error>;
}

#[derive(Debug, Clone)]
pub struct Proxy<H> {
    pub host: H,
    pub administration: Administration,
    pub directory: String,
}

#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    #[error("a route of {host} cannot match the path {path:?}, which has to start with `/` and hold neither a query nor a fragment")]
    Path { host: String, path: String },
    #[error("HTTP route for {host}{path} appears more than once on {entry_point}")]
    Duplicate { host: String, path: String, entry_point: String },
    #[error("{}", _0.iter().format("\n"))]
    Unready(Vec<UnreadyBackend>),
    #[error("could not resolve Traefik upstream {host}")]
    Resolve {
        host: String,
        #[source]
        source: std::io::Error,
    },
    #[error("could not write a Traefik configuration as JSON")]
    Encode(#[from] serde_json::Error),
    #[error("could not read the JSON of a Traefik file or answer")]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("Traefik has not loaded {}{}", files.iter().format(", "), listed(reasons))]
    Unloaded { files: Vec<String>, reasons: Vec<String> },
    #[error("no certificate covers {}{}", names.iter().format(", "), listed(reasons))]
    Uncertified { names: BTreeSet<String>, reasons: Vec<String> },
    #[error("the proxy gave no answer within {within:?}")]
    Unanswered { within: Duration },
    #[cfg(feature = "docker")]
    #[error(transparent)]
    Docker(Box<DockerError>),
    #[cfg(feature = "opentelemetry")]
    #[error("could not read the metrics of Traefik to their end")]
    Interrupted(#[from] tokio::task::JoinError),
}

#[cfg(feature = "docker")]
impl From<DockerError> for RouteError {
    fn from(source: DockerError) -> Self { Self::Docker(Box::new(source)) }
}

fn listed(reasons: &[String]) -> impl fmt::Display { reasons.iter().format_with("", |reason, written| written(&format_args!("; {reason}"))) }

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<H: Host> Proxy<H> {
    // --- [OBSERVATION]

    async fn get_json<T: DeserializeOwned>(&self, endpoint: &str) -> Result<T, H::Error> {
        decode(&self.host.get(&format!("http://{}/api/{endpoint}", self.administration.address())).await?).map_err(Into::into)
    }

    pub async fn loaded(&self) -> Result<LoadedConfiguration, H::Error> { self.get_json("rawdata").await }

    pub async fn answering(&self, within: Duration) -> Result<LoadedConfiguration, H::Error> { poll_until(within, async || self.loaded().await, |_| true).await }

    pub async fn active_backends(&self) -> Result<BTreeSet<SocketAddr>, H::Error> {
        let routed = self.addresses(self.loaded().await?.endpoints()).await?;
        Ok(routed.into_iter().chain(self.connected().await?).collect())
    }

    async fn connected(&self) -> Result<BTreeSet<SocketAddr>, H::Error> { Ok(self.host.peers().await?.into_iter().map(canonical).collect()) }

    async fn addresses(&self, endpoints: impl IntoIterator<Item = Endpoint>) -> Result<BTreeSet<SocketAddr>, H::Error> {
        let (mut addresses, names): (BTreeSet<_>, BTreeSet<_>) = endpoints.into_iter().partition_map(|endpoint| match endpoint {
            Endpoint::Socket(socket) => Either::Left(canonical(socket)),
            Endpoint::Name { host, port } => Either::Right((host, port)),
        });
        for (host, port) in names {
            addresses.extend(self.host.resolve(&host, port).await?.into_iter().map(canonical));
        }
        Ok(addresses)
    }

    async fn logged_errors(&self, field: &str, matches: impl Fn(&str) -> bool) -> Vec<String> {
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

    fn path(&self, file: &str) -> String { format!("{}/{}", self.directory, Routes::file_name(file)) }

    pub async fn installed(&self, file: &str) -> Result<Option<Routes>, H::Error> {
        let contents = self.host.read(&self.path(file)).await?;
        Ok(contents.map(|contents| Routes::read(&contents).map(|routes| routes.without_marker(file))).transpose()?)
    }

    pub async fn is_current(&self, file: &str, routes: &Routes, loaded: &LoadedConfiguration) -> Result<bool, H::Error> {
        Ok(loaded.serves(file, routes) && self.host.read(&self.path(file)).await? == routes.contents(file)?)
    }

    pub async fn install<'files>(&self, files: impl IntoIterator<Item = (&'files str, &'files Routes)>, within: Duration) -> Result<LoadedConfiguration, H::Error> {
        let files = files.into_iter().collect::<Vec<_>>();
        if files.is_empty() {
            return self.loaded().await;
        }
        let contents = files.iter().map(|(file, routes)| Ok((self.path(file), routes.contents(file)?))).collect::<Result<_, RouteError>>()?;
        self.host.write(&contents).await?;
        let is_final = |issues: &[ConfigurationIssue]| issues.is_empty() || issues.iter().any(|issue| matches!(issue, ConfigurationIssue::Rejected(_)));
        let observe = async || self.loaded().await.map(|loaded| (files.iter().map(|(file, routes)| loaded.issues(file, routes)).collect::<Option<Vec<_>>>().map(|issues| issues.concat()), loaded));
        let (issues, loaded) = poll_until(within, observe, |(issues, _)| issues.as_deref().is_some_and(is_final)).await?;
        let reasons = match issues {
            Some(issues) => issues.into_iter().map(ConfigurationIssue::into_reason).collect(),
            None => {
                let rejected = self.logged_errors("providerName", |provider| provider == "file").await.pop();
                let error = rejected.unwrap_or_else(|| format!("its log names the file in {} that is invalid", self.directory));
                vec![format!("it keeps its earlier configuration while one file in the folder is invalid: {error}")]
            }
        };
        reasons.is_empty().ok_or_else(|| RouteError::Unloaded { files: contents.into_keys().collect(), reasons })?;
        Ok(loaded)
    }
}

const fn canonical(socket: SocketAddr) -> SocketAddr { SocketAddr::new(socket.ip().to_canonical(), socket.port()) }

// --- [POLLING]

async fn poll_until<T, E: From<RouteError>>(within: Duration, observe: impl AsyncFn() -> Result<T, E>, is_settled: impl Fn(&T) -> bool) -> Result<T, E> {
    const REQUEST: RangeInclusive<Duration> = Duration::from_secs(5)..=Duration::from_secs(30);
    let started = Instant::now();
    let left = || within.saturating_sub(started.elapsed());
    let longest = (within / 100).clamp(Duration::from_secs(1), Duration::from_secs(5));
    let mut waits = ExponentialBuilder::default().with_jitter().with_min_delay(Duration::from_millis(50)).with_max_delay(longest).without_max_times().build();
    loop {
        let limit = left().clamp(*REQUEST.start(), *REQUEST.end());
        let last = timeout(limit, observe()).await.unwrap_or_else(|_| Err(RouteError::Unanswered { within: limit }.into()));
        match last {
            last if left().is_zero() || last.as_ref().is_ok_and(&is_settled) => break last,
            _ => sleep(waits.next().unwrap_or(longest).min(left())).await,
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::certificates::CertificateMetadata;
pub use self::configuration::Routes;
pub use self::health::{Expected, HealthRequest, Probe, Unreadiness, UnreadyBackend};
pub use self::routes::{Backend, Endpoint, Route, revision};
pub use self::runtime::LoadedConfiguration;
pub use self::switch::{Drain, Previous, Release, Stage, Switch, SwitchError, Switched};
#[cfg(feature = "opentelemetry")]
pub use self::traffic::{Traffic, TrafficError};
