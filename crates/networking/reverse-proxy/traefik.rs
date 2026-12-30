use core::net::{Ipv4Addr, SocketAddr};
use core::{fmt, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use async_trait::async_trait;
use backon::{BackoffBuilder, ExponentialBuilder};
use http::StatusCode;
use itertools::Itertools;
use secrecy::SecretSlice;
use serde::{Deserialize, de::DeserializeOwned};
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

// --- [VALUES] --------------------------------------------------------------------------

const RECONNECTS_WITHIN: Duration = Duration::from_secs(10);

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
    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, RouteError>;

    async fn write(&self, files: &BTreeMap<String, Option<SecretSlice<u8>>>) -> Result<(), RouteError>;

    async fn get(&self, url: &str) -> Result<Vec<u8>, RouteError>;

    async fn check(&self, requests: &[HealthRequest]) -> Result<Vec<Result<StatusCode, String>>, RouteError>;

    async fn log(&self) -> Result<Vec<u8>, RouteError>;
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
    #[error("{route} is routed more than once")]
    Duplicate { route: String },
    #[error("the revision {revision} cannot hold `@`, which separates the provider in names of Traefik")]
    Revision { revision: String },
    #[error("{}", _0.iter().format("\n"))]
    Unready(Vec<UnreadyBackend>),
    #[error("could not write a Traefik configuration as JSON")]
    Encode(#[from] serde_json::Error),
    #[error("could not read the JSON of a Traefik file or answer")]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("Traefik has not loaded {}{}", files.iter().format(", "), listed(reasons))]
    Unloaded { files: Vec<String>, reasons: Vec<String> },
    #[error("no certificate covers {host}{}", listed(reasons))]
    Uncertified { host: String, reasons: Vec<String> },
    #[error("a name takes its certificate from Traefik's resolver or from a file, and {} would have both", names.iter().format(", "))]
    Overlapping { names: BTreeSet<SubjectName> },
    #[error("this Traefik was started without a resolver, so it cannot order certificates")]
    ResolverAbsent,
    #[error("the group leaves this proxy out, which may serve the former or the next routes since a switch that was interrupted")]
    LeftOut,
    #[error("the proxy gave no answer within {within:?}")]
    Unanswered { within: Duration },
    #[error("the host of the proxy did not do what it was asked")]
    Host(#[from] io::Error),
    #[cfg(feature = "docker")]
    #[error(transparent)]
    Docker(Box<DockerError>),
    #[cfg(feature = "opentelemetry")]
    #[error("could not read the metrics of Traefik to their end")]
    Interrupted(#[from] tokio::task::JoinError),
}

impl RouteError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Path { .. } | Self::Duplicate { .. } | Self::Revision { .. } | Self::Unready(_) | Self::Overlapping { .. } | Self::ResolverAbsent | Self::LeftOut => ErrorKind::InvalidInput,
            Self::Encode(_) => ErrorKind::InvalidData,
            Self::Decode(_) | Self::Unloaded { .. } | Self::Uncertified { .. } => ErrorKind::Other,
            Self::Unanswered { .. } => ErrorKind::TimedOut,
            Self::Host(source) => source.kind(),
            #[cfg(feature = "docker")]
            Self::Docker(source) => source.kind(),
            #[cfg(feature = "opentelemetry")]
            Self::Interrupted(_) => ErrorKind::Other,
        }
    }

    fn is_disconnected(&self) -> bool {
        match self {
            Self::Host(source) => matches!(source.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted | ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset | ErrorKind::NotConnected),
            #[cfg(feature = "docker")]
            Self::Docker(source) => source.is_disconnected(),
            #[cfg(feature = "opentelemetry")]
            Self::Interrupted(_) => false,
            Self::Path { .. }
            | Self::Duplicate { .. }
            | Self::Revision { .. }
            | Self::Unready(_)
            | Self::Encode(_)
            | Self::Decode(_)
            | Self::Unloaded { .. }
            | Self::Uncertified { .. }
            | Self::Overlapping { .. }
            | Self::ResolverAbsent
            | Self::LeftOut
            | Self::Unanswered { .. } => false,
        }
    }
}

#[cfg(feature = "docker")]
impl From<DockerError> for RouteError {
    fn from(source: DockerError) -> Self { Self::Docker(Box::new(source)) }
}

fn listed(reasons: &[String]) -> impl fmt::Display { reasons.iter().format_with("", |reason, written| written(&format_args!("; {reason}"))) }

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<H: Host> Proxy<H> {
    // --- [OBSERVATION]

    async fn get_json<T: DeserializeOwned>(&self, endpoint: &str) -> Result<T, RouteError> { decode(&self.host.get(&format!("http://{}/api/{endpoint}", self.administration.address())).await?) }

    pub async fn loaded(&self) -> Result<LoadedConfiguration, RouteError> { self.get_json("rawdata").await }

    pub async fn answering(&self, within: Duration) -> Result<LoadedConfiguration, RouteError> { poll_until(within, async || self.loaded().await, |_| true).await }

    pub async fn entry_points(&self) -> Result<BTreeSet<String>, RouteError> {
        #[derive(Deserialize)]
        struct Listed {
            name: String,
        }
        let entry_points = self.get_json::<Vec<Listed>>(&format!("entrypoints?per_page={}", i32::MAX)).await?;
        Ok(entry_points.into_iter().map(|entry_point| entry_point.name).collect())
    }

    async fn logged_errors(&self, field: &str, matches: impl Fn(&str) -> bool) -> BTreeMap<String, String> {
        let log = self.host.log().await.unwrap_or_default();
        let errors = log.split(|byte| *byte == b'\n').filter_map(|line| {
            let entry = decode::<Value>(line).ok()?;
            let text = |key: &str| entry.get(key)?.as_str();
            let value = text(field).filter(|value| text("level") == Some("error") && matches(value))?;
            Some((value.to_owned(), text("error").or_else(|| text("message")).unwrap_or_default().to_owned()))
        });
        errors.collect()
    }

    // --- [FILES]

    fn path(&self, file: &str) -> String { format!("{}/{}", self.directory, Routes::file_name(file)) }

    pub async fn installed(&self, file: &str) -> Result<Option<Routes>, RouteError> {
        let contents = self.host.read(&self.path(file)).await?;
        contents.map(|contents| Routes::read(&contents).map(|routes| routes.without_marker(file))).transpose()
    }

    pub async fn is_current(&self, file: &str, routes: &Routes, loaded: &LoadedConfiguration) -> Result<bool, RouteError> {
        Ok(loaded.serves(file, routes) && self.host.read(&self.path(file)).await? == routes.contents(file)?)
    }

    pub async fn install<'files>(&self, files: impl IntoIterator<Item = (&'files str, &'files Routes)>, within: Duration) -> Result<LoadedConfiguration, RouteError> {
        let files = files.into_iter().collect::<Vec<_>>();
        self.load(self.contents(files.iter().copied())?, within, |loaded| files.iter().map(|(file, routes)| loaded.issues(file, routes)).collect::<Option<Vec<_>>>().map(|issues| issues.concat()))
            .await
    }

    fn contents<'files>(&self, files: impl IntoIterator<Item = (&'files str, &'files Routes)>) -> Result<BTreeMap<String, Option<SecretSlice<u8>>>, RouteError> {
        files.into_iter().map(|(file, routes)| Ok((self.path(file), routes.contents(file)?.map(SecretSlice::from)))).collect()
    }

    async fn upload(&self, contents: &BTreeMap<String, Option<SecretSlice<u8>>>, within: Duration) -> Result<(), RouteError> {
        let limit = request_limit(within);
        timeout(limit, self.host.write(contents)).await.unwrap_or_else(|_| Err(RouteError::Unanswered { within: limit }))
    }

    async fn load(
        &self,
        contents: BTreeMap<String, Option<SecretSlice<u8>>>,
        within: Duration,
        issues: impl Fn(&LoadedConfiguration) -> Option<Vec<ConfigurationIssue>>,
    ) -> Result<LoadedConfiguration, RouteError> {
        if contents.is_empty() {
            return self.loaded().await;
        }
        self.upload(&contents, within).await?;
        let is_final = |issues: &[ConfigurationIssue]| issues.is_empty() || issues.iter().any(|issue| matches!(issue, ConfigurationIssue::Rejected(_)));
        let observe = async || self.loaded().await.map(|loaded| (issues(&loaded), loaded));
        let (issues, loaded) = poll_until(within, observe, |(issues, _)| issues.as_deref().is_some_and(is_final)).await?;
        let reasons = match issues {
            Some(issues) => issues.into_iter().map(ConfigurationIssue::into_reason).collect(),
            None => {
                let rejected = self.logged_errors("providerName", |provider| provider == "file").await.into_values().next();
                let error = rejected.unwrap_or_else(|| format!("its log names the file in {} that is invalid", self.directory));
                vec![format!("it keeps its earlier configuration while one file in the folder is invalid: {error}")]
            }
        };
        reasons.is_empty().ok_or_else(|| RouteError::Unloaded { files: contents.into_keys().collect(), reasons }).map(|()| loaded)
    }
}

// --- [POLLING]

fn request_limit(left: Duration) -> Duration { left.clamp(Duration::from_secs(5), Duration::from_secs(30)) }

async fn poll_until<T>(within: Duration, observe: impl AsyncFn() -> Result<T, RouteError>, is_settled: impl Fn(&T) -> bool) -> Result<T, RouteError> {
    let started = Instant::now();
    let left = || within.saturating_sub(started.elapsed());
    let longest = (within / 100).clamp(Duration::from_secs(1), Duration::from_secs(5));
    let mut waits = ExponentialBuilder::default().with_jitter().with_min_delay(Duration::from_millis(50)).with_max_delay(longest).without_max_times().build();
    let mut lost = None::<Instant>;
    loop {
        let limit = request_limit(left());
        let last = timeout(limit, observe()).await.unwrap_or_else(|_| Err(RouteError::Unanswered { within: limit }));
        lost = last.as_ref().err().filter(|failure| failure.is_disconnected()).map(|_| lost.unwrap_or_else(Instant::now));
        let is_gone = lost.is_some_and(|since| since.elapsed() >= RECONNECTS_WITHIN);
        match last {
            last if is_gone || left().is_zero() || last.as_ref().is_ok_and(&is_settled) => break last,
            _ => sleep(waits.next().unwrap_or(longest).min(left())).await,
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_certificates::{Certificate, Domain, SubjectName};

pub use self::certificates::{CertificateName, Certificates, ServedCertificate};
pub use self::configuration::Routes;
pub use self::health::{Check, Connection, Expected, HealthRequest, Probe, Question, Unreadiness, UnreadyBackend};
pub use self::routes::{Endpoint, HttpBackend, HttpRoute, Protocol, Revision, Route, TcpBackend, TcpRoute};
pub use self::runtime::LoadedConfiguration;
pub use self::switch::{Change, Failure, Proxies, RouteState, SwitchError};
#[cfg(feature = "opentelemetry")]
pub use self::traffic::{Traffic, TrafficError};
