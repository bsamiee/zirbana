use core::{error::Error, mem::DropGuard, net::IpAddr, num::NonZero, time::Duration};
use std::{collections::HashMap, error::Report, io, sync::Arc};

use backon::{BackoffBuilder, ExponentialBuilder, Retryable};
use bollard::models::{NetworkInspect, SystemInfo};
use futures::future::{self, BoxFuture};
use futures::{FutureExt, Stream, StreamExt, stream};
use itertools::Itertools;
use oci_spec::image::Platform;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::Instrument;
use zirbana_registry::{Client, platforms};

use self::transport::{Connector, RequestPolicy};
use crate::{errors::DockerError, ownership::Project, progress::Observer};

// --- [MODULES] -------------------------------------------------------------------------

pub mod hosts;
mod transport;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RESPONSE_LIMIT: Duration = Duration::from_mins(2);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gateway {
    Bridge(IpAddr),
    Native,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Daemon {
    pub id: String,
    pub platform: Platform,
    pub gateway: Gateway,
    pub info: SystemInfo,
}

#[derive(Debug, Clone, Default)]
struct Background {
    running: TaskTracker,
    abandoned: TaskTracker,
    releases: TaskTracker,
    closed: CancellationToken,
}

#[derive(derive_more::Debug, Clone)]
pub struct Docker {
    api: bollard::Docker,
    connector: Connector,
    requests: Arc<RequestPolicy>,
    #[debug(skip)]
    pub(crate) observer: Option<Observer>,
    pub(crate) registry: Arc<Client>,
    background: Background,
}

impl Docker {
    const ANSWER_LIMIT: Duration = Duration::from_secs(10);

    pub fn connect(host: Host) -> Result<Self, DockerError> {
        let connector = Connector::new(host);
        Ok(Self { api: transport::connect(connector.clone())?, connector, requests: Arc::default(), observer: None, registry: Arc::default(), background: Background::default() })
    }

    pub const fn api(&self) -> &bollard::Docker { &self.api }
    pub const fn host(&self) -> &Host { &self.connector.host }
    pub fn observer(&self) -> Option<Observer> { self.observer.clone() }
    pub(crate) fn response_limit(&self) -> Duration { self.requests.timeout.unwrap_or(RESPONSE_LIMIT) }

    pub fn project(&self, project: &Project, concurrency: NonZero<usize>) -> ProjectClient { ProjectClient { docker: self.clone(), project: project.clone(), concurrency } }
    pub fn observed(self, observer: Observer) -> Self { Self { observer: Some(observer), ..self } }
    pub fn with_registry(self, registry: Arc<Client>) -> Self { Self { registry, ..self } }
    pub fn with_request_timeout(self, limit: Duration) -> Self { self.with_requests(|requests| RequestPolicy { timeout: Some(limit), ..requests }) }

    pub fn fenced(self, fence: impl Fn() -> BoxFuture<'static, io::Result<()>> + Send + Sync + 'static) -> Self {
        self.with_requests(|requests| RequestPolicy { fence: Some(Arc::new(fence)), ..requests })
    }

    pub(crate) async fn pass_fence(&self) -> Result<(), DockerError> { self.requests.pass().await }
    pub(crate) fn unfenced(&self) -> Self { self.clone().with_requests(|requests| RequestPolicy { fence: None, ..requests }) }

    fn with_requests(self, change: impl FnOnce(RequestPolicy) -> RequestPolicy) -> Self {
        let requests = Arc::new(change((*self.requests).clone()));
        let sent = Arc::clone(&requests);
        let api = self.api.with_request_modifier(move |mut request| {
            request.extensions_mut().insert(Arc::clone(&sent));
            request
        });
        Self { api, requests, ..self }
    }

    // --- [BACKGROUND]

    pub fn guard<T, E, Release>(&self, held: T, left: &'static str, release: impl FnOnce(Self, T) -> Release + Send + Sync + 'static) -> DropGuard<T, Box<dyn FnOnce(T) + Send + Sync>>
    where
        T: Send + 'static,
        E: Error + From<DockerError> + Send + 'static,
        Release: Future<Output = Result<(), E>> + Send + 'static,
    {
        let (docker, runtime) = (self.clone(), Handle::current());
        let leave = move |held| {
            let (connection, releases) = (docker.host().machine.keep_open(), docker.background.releases.clone());
            let own = Self { background: Background { releases: releases.clone(), ..Background::default() }, ..docker.unfenced() };
            let releasing = async move {
                let _connection = connection;
                ended(&docker.background.running).await;
                let released = own.unless_silent(release(own.clone(), held).boxed()).await;
                released.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "{left}"));
            };
            drop(releases.spawn_on(releasing.in_current_span(), &runtime));
        };
        DropGuard::new(held, Box::new(leave))
    }

    pub async fn finished(&self) {
        ended(&self.background.running).await;
        ended(&self.background.releases).await;
    }

    pub async fn shutdown(&self) {
        self.background.closed.cancel();
        ended(&self.background.running).await;
    }

    pub(crate) async fn finishing<T, E>(&self, effect: BoxFuture<'static, Result<T, E>>) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<DockerError> + Send + 'static,
    {
        let interrupted = || E::from(DockerError::from(io::Error::from(io::ErrorKind::Interrupted)));
        let (docker, connection, (caller, mut abandonment)) = (self.clone(), self.host().machine.keep_open(), oneshot::channel());
        let finishing = async move {
            let _connection = connection;
            let done = tokio::select! {
                biased;
                () = docker.background.closed.cancelled() => Err(interrupted()),
                done = docker.unless_silent(effect) => done,
            };
            match abandonment.try_recv() {
                Ok(_abandoned) => {
                    drop(done);
                    Err(interrupted())
                }
                Err(_) => done,
            }
        };
        let running = self.background.running.spawn(finishing.in_current_span());
        let waiting = DropGuard::new(caller, |caller| drop(caller.send(self.background.abandoned.token())));
        let done = running.await;
        drop(DropGuard::dismiss(waiting));
        joined(done)?
    }

    pub(crate) async fn abandoned(&self) { ended(&self.background.abandoned).await; }

    // --- [ANSWERS]

    pub async fn open_stream(&self) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, DockerError> { self.connector.open().await.map_err(DockerError::from) }

    pub async fn daemon(&self) -> Result<Daemon, DockerError> {
        let asked = async { Ok::<_, DockerError>(future::join3(self.platform(), self.api.info(), self.network("bridge")).await) };
        let (platform, info, bridge) = self.unless_silent(asked).await?;
        let (platform, info) = (platform?, info?);
        let id = identity(info.id.clone())?;
        let is_translated = self.host().is_virtual || matches!(info.operating_system.as_deref(), Some("Docker Desktop" | "OrbStack"));
        let gateway = if is_translated { Gateway::Native } else { gateway(bridge?)? };
        let containerd = info.driver_status.iter().flatten().any(|pair| *pair == ["driver-type", "io.containerd.snapshotter.v1"]);
        containerd.ok_or_else(|| DockerError::ImageStore { driver: info.driver.clone().unwrap_or_default() })?;
        Ok(Daemon { id, platform, gateway, info })
    }

    pub async fn daemon_id(&self) -> Result<String, DockerError> { self.unless_silent(async { identity(self.api.info().await?.id) }).await }

    pub(crate) async fn platform(&self) -> Result<Platform, DockerError> {
        let version = self.api.version().await?;
        let (os, architecture) = version.os.zip(version.arch).ok_or_else(|| DockerError::missing("daemon platform"))?;
        Ok(platforms::new(os.as_str().into(), architecture.as_str().into(), None))
    }

    async fn unless_silent<T, E: From<DockerError>>(&self, work: impl Future<Output = Result<T, E>>) -> Result<T, E> {
        tokio::select! {
            biased;
            done = work => done,
            silent = self.silent() => Err(silent.into()),
        }
    }

    async fn silent(&self) -> DockerError {
        const SILENCE: Duration = Duration::from_mins(1);
        loop {
            sleep(Self::ANSWER_LIMIT).await;
            if let Err(silent) = self.answers(SILENCE).await {
                break silent;
            }
        }
    }

    async fn answers(&self, patience: Duration) -> Result<(), DockerError> {
        let (deadline, limit) = (Instant::now() + patience, if patience.is_zero() { Self::ANSWER_LIMIT } else { patience.min(Self::ANSWER_LIMIT) });
        let asked = (|| within(limit, "ping", self.api.ping())).retry(repeats(Duration::from_secs(1))).when(|failure| failure.is_disconnected() && Instant::now() < deadline);
        match asked.await {
            Err(silent) if silent.status().is_none() || silent.is_disconnected() => Err(silent),
            Ok(_) | Err(_) => Ok(()),
        }
    }
}

#[derive(Debug, Clone, derive_more::Deref)]
pub struct ProjectClient {
    #[deref]
    pub docker: Docker,
    pub project: Project,
    pub concurrency: NonZero<usize>,
}

impl ProjectClient {
    pub fn with(self, change: impl FnOnce(Docker) -> Docker) -> Self { Self { docker: change(self.docker), ..self } }
    pub(crate) fn unfenced(&self) -> Self { self.clone().with(|docker| docker.unfenced()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn joined<T>(task: Result<T, tokio::task::JoinError>) -> Result<T, DockerError> { task.map_err(|source| io::Error::from(source).into()) }
pub(crate) fn repeats(longest: Duration) -> ExponentialBuilder { ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(longest).with_jitter().without_max_times() }
pub(crate) fn pauses(longest: Duration) -> impl Stream<Item = ()> { stream::iter(repeats(longest).build()).then(sleep) }
pub(crate) fn filters(key: &str, values: Vec<String>) -> HashMap<String, Vec<String>> { HashMap::from([(key.to_owned(), values)]) }

pub(crate) async fn within<T, E: Into<DockerError>>(limit: Duration, subject: &str, work: impl Future<Output = Result<T, E>>) -> Result<T, DockerError> {
    timeout(limit, work).await.map_err(|_| DockerError::TimedOut { subject: subject.to_owned() })?.map_err(E::into)
}

pub(crate) async fn run_bounded<T>(attempts: Vec<impl Future<Output = Result<T, DockerError>>>, bound: NonZero<usize>) -> Result<Vec<T>, DockerError> {
    DockerError::gather(stream::iter(attempts).buffer_unordered(bound.get()).collect::<Vec<_>>().await)
}

pub(crate) fn warn(subject: &str, warnings: impl IntoIterator<Item = String>) {
    warnings.into_iter().filter(|warning| !warning.is_empty()).for_each(|warning| tracing::warn!(subject, warning, "Docker answered with a warning"));
}

async fn ended(tasks: &TaskTracker) {
    tasks.close();
    tasks.wait().await;
}

fn identity(id: Option<String>) -> Result<String, DockerError> { id.filter(|id| !id.is_empty()).ok_or_else(|| DockerError::missing("daemon ID")) }

fn gateway(bridge: Option<NetworkInspect>) -> Result<Gateway, DockerError> {
    let addresses = bridge.and_then(|network| network.ipam?.config).into_iter().flatten().filter_map(|config| config.gateway);
    let read = |address: String| address.parse::<IpAddr>().map_err(|source| DockerError::malformed(format!("address `{address}` of the bridge network"), source));
    addresses.map(read).process_results(|parsed| parsed.min_by_key(IpAddr::is_ipv6).map_or(Gateway::Native, Gateway::Bridge))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::hosts::Host;
