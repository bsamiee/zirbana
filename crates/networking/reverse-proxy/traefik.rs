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

use self::configuration::{File, decode};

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
    #[error("{}", unready(_0))]
    Unready(BTreeMap<HealthRequest, Result<StatusCode, String>>),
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
}

impl RouteError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Path { .. } | Self::Duplicate { .. } | Self::Revision { .. } | Self::Unready(_) | Self::Overlapping { .. } | Self::ResolverAbsent | Self::LeftOut => ErrorKind::InvalidInput,
            Self::Decode(_) | Self::Unloaded { .. } | Self::Uncertified { .. } => ErrorKind::Other,
            Self::Unanswered { .. } => ErrorKind::TimedOut,
            Self::Host(source) => source.kind(),
            #[cfg(feature = "docker")]
            Self::Docker(source) => source.kind(),
        }
    }

    fn is_disconnected(&self) -> bool {
        let is_unreachable = cfg_select! {
            feature = "docker" => matches!(self, Self::Docker(source) if source.is_disconnected()),
            _ => false,
        };
        let is_severed = |kind| matches!(kind, ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted | ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset | ErrorKind::NotConnected);
        is_unreachable || matches!(self, Self::Host(source) if is_severed(source.kind()))
    }
}

#[cfg(feature = "docker")]
impl From<DockerError> for RouteError {
    fn from(source: DockerError) -> Self { Self::Docker(Box::new(source)) }
}

fn listed(reasons: &[String]) -> impl fmt::Display { reasons.iter().format_with("", |reason, written| written(&format_args!("; {reason}"))) }

fn unready(backends: &BTreeMap<HealthRequest, Result<StatusCode, String>>) -> impl fmt::Display {
    backends.iter().format_with("\n", |(request, answer), written| match answer {
        Ok(status) => written(&format_args!("backend {request} is not ready: it answered HTTP {status}")),
        Err(reason) => written(&format_args!("backend {request} is not ready: {reason}")),
    })
}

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

    fn path(&self, file: &str) -> String { format!("{}/{file}.yml", self.directory) }

    pub async fn installed(&self, file: &str) -> Result<Option<Configuration>, RouteError> { self.host.read(&self.path(file)).await?.map(|contents| decode(&contents)).transpose() }

    pub async fn install<'files>(&self, files: impl IntoIterator<Item = (&'files str, &'files Routes)>, within: Duration) -> Result<(), RouteError> {
        let (started, files) = (Instant::now(), files.into_iter().collect::<Vec<_>>());
        if files.is_empty() {
            return Ok(());
        }
        let loaded = self.answering(within).await?;
        let unserved = files.into_iter().filter(|(file, routes)| !loaded.serves(file, routes)).collect::<Vec<_>>();
        self.put(&unserved, within.saturating_sub(started.elapsed())).await
    }

    async fn put(&self, files: &[(&str, &Routes)], within: Duration) -> Result<(), RouteError> {
        if files.is_empty() {
            return Ok(());
        }
        let loaded = self.load(&rendered(files.iter().copied()), within).await?;
        let reasons = files.iter().flat_map(|(_, routes)| loaded.issues(routes)).collect::<Vec<_>>();
        reasons.is_empty().ok_or_else(|| RouteError::Unloaded { files: files.iter().map(|(file, _)| self.path(file)).collect(), reasons })
    }

    async fn load(&self, files: &BTreeMap<String, Option<File>>, within: Duration) -> Result<LoadedConfiguration, RouteError> {
        self.upload(files, within).await?;
        let is_loaded = |loaded: &LoadedConfiguration| files.iter().all(|(name, file)| loaded.files.get(name) == file.as_ref().map(|file| &file.marker));
        let loaded = poll_until(within, async || self.loaded().await, is_loaded).await?;
        if is_loaded(&loaded) {
            return Ok(loaded);
        }
        let rejected = self.logged_errors("providerName", |provider| provider == "file").await.into_values().next();
        let error = rejected.unwrap_or_else(|| format!("its log names the file in {} that is invalid", self.directory));
        let reason = format!("it keeps its earlier configuration while one file in the folder is invalid: {error}");
        Err(RouteError::Unloaded { files: files.keys().map(|name| self.path(name)).collect(), reasons: vec![reason] })
    }

    async fn upload(&self, files: &BTreeMap<String, Option<File>>, within: Duration) -> Result<(), RouteError> {
        let limit = request_limit(within);
        let contents = files.iter().map(|(name, file)| (self.path(name), file.as_ref().map(|file| file.contents.clone()))).collect();
        timeout(limit, self.host.write(&contents)).await.unwrap_or_else(|_| Err(RouteError::Unanswered { within: limit }))
    }
}

fn rendered<'files>(files: impl IntoIterator<Item = (&'files str, &'files Routes)>) -> BTreeMap<String, Option<File>> {
    files.into_iter().map(|(name, routes)| (name.to_owned(), (!routes.is_empty()).then(|| routes.file(name)))).collect()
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
pub use self::configuration::Configuration;
pub use self::health::{Check, Expected, HealthRequest, Probe};
pub use self::routes::{Backend, Endpoint, Http, Listener, Protocol, Revision, Route, Routes};
pub use self::runtime::LoadedConfiguration;
pub use self::switch::{Failure, Proxies, RouteState, SwitchError};
#[cfg(feature = "opentelemetry")]
pub use self::traffic::{Traffic, TrafficError};
