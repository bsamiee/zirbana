use core::{mem::DropGuard, net::IpAddr, num::NonZero, pin::pin, time::Duration};
use std::{collections::HashMap, error::Report, io, sync::Arc};

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::models::{NetworkInspect, SystemInfo};
use futures::{FutureExt, Stream, StreamExt, future, future::BoxFuture, future::OptionFuture, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::image::Platform;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::runtime::Handle;
use tokio::sync::{Notify, oneshot};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::Instrument;
use validated::Validated;
use zirbana_registry::{Client, platforms};

use self::transport::{Connector, RequestPolicy};
use crate::{errors::DockerError, progress::Observer};

// --- [MODULES] -------------------------------------------------------------------------

pub mod hosts;
pub(crate) mod subscription;
mod transport;

// --- [VALUES] --------------------------------------------------------------------------

const ANSWER_LIMIT: Duration = Duration::from_secs(10);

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

#[derive(Debug, Clone)]
struct Effects {
    running: TaskTracker,
    abandoned: TaskTracker,
    closed: CancellationToken,
}

impl Effects {
    fn new() -> Self { Self { running: awaited_tasks(), abandoned: awaited_tasks(), closed: CancellationToken::new() } }
}

#[derive(derive_more::Debug, Clone)]
pub struct Docker {
    api: bollard::Docker,
    connector: Connector,
    requests: Arc<RequestPolicy>,
    #[debug(skip)]
    pub(crate) observer: Option<Observer>,
    pub(crate) registry: Option<Arc<Client>>,
    effects: Effects,
    releases: TaskTracker,
}

impl Docker {
    pub fn connect(host: Host) -> Result<Self, DockerError> {
        let connector = Connector::new(host);
        Ok(Self { api: transport::connect(connector.clone())?, connector, requests: Arc::default(), observer: None, registry: None, effects: Effects::new(), releases: awaited_tasks() })
    }

    #[must_use]
    pub const fn api(&self) -> &bollard::Docker { &self.api }

    #[must_use]
    pub const fn host(&self) -> &Host { &self.connector.host }

    #[must_use]
    pub fn observed(self, observer: Observer) -> Self { Self { observer: Some(observer), ..self } }

    #[must_use]
    pub fn with_registry(self, registry: Arc<Client>) -> Self { Self { registry: Some(registry), ..self } }

    #[must_use]
    pub fn observer(&self) -> Option<Observer> { self.observer.clone() }

    #[must_use]
    pub fn fenced(self, fence: impl Fn() -> BoxFuture<'static, io::Result<()>> + Send + Sync + 'static) -> Self {
        self.with_requests(|requests| RequestPolicy { fence: Some(Arc::new(fence)), ..requests })
    }

    pub(crate) async fn pass_fence(&self) -> Result<(), DockerError> {
        let passing = self.requests.fence.as_ref().map(|fence| fence());
        OptionFuture::from(passing).await.unwrap_or(Ok(())).map_err(DockerError::Fenced)
    }

    pub(crate) fn unfenced(&self) -> Self { self.clone().with_requests(|requests| RequestPolicy { fence: None, ..requests }) }

    #[must_use]
    pub fn with_request_timeout(self, limit: Duration) -> Self { self.with_requests(|requests| RequestPolicy { timeout: Some(limit), ..requests }) }

    pub(crate) fn response_limit(&self) -> Duration { self.requests.timeout.unwrap_or(RESPONSE_LIMIT) }

    pub(crate) fn notify_on_headers(&self, accepted: Arc<Notify>) -> Self { self.clone().with_requests(|requests| RequestPolicy { accepted: Some(accepted), ..requests }) }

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

    pub(crate) async fn finishing<T, E>(&self, effect: BoxFuture<'static, Result<T, E>>) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<DockerError> + Send + 'static,
    {
        let interrupted = || E::from(DockerError::from(io::Error::from(io::ErrorKind::Interrupted)));
        let (docker, connection, (caller, mut abandonment)) = (self.clone(), self.host().background_task(), oneshot::channel());
        let finishing = async move {
            let _connection = connection;
            let done = tokio::select! {
                biased;
                () = docker.effects.closed.cancelled() => Err(interrupted()),
                done = effect => done,
                silent = docker.silent() => Err(silent.into()),
            };
            match abandonment.try_recv() {
                Ok(_abandoned) => {
                    drop(done);
                    Err(interrupted())
                }
                Err(_) => done,
            }
        };
        let running = self.effects.running.spawn(finishing.in_current_span());
        let waiting = DropGuard::new(caller, |caller| drop(caller.send(self.effects.abandoned.token())));
        let done = running.await;
        drop(DropGuard::dismiss(waiting));
        joined(done)?
    }

    pub(crate) async fn abandoned(&self) { self.effects.abandoned.wait().await; }

    pub fn release_later<Release>(&self, runtime: &Handle, release: impl FnOnce(Self) -> Release + Send + 'static)
    where Release: Future<Output = ()> + Send + 'static {
        let (connection, running) = (self.host().background_task(), self.effects.running.clone());
        let docker = Self { effects: Effects::new(), ..self.unfenced() };
        let releasing = async move {
            let _connection = connection;
            running.wait().await;
            let engine = docker.clone();
            tokio::select! {
                () = release(docker).boxed() => (),
                silent = engine.silent() => tracing::warn!(error = %Report::new(&silent), "Docker fell silent while something was released in the background"),
            }
        };
        drop(self.releases.spawn_on(releasing.in_current_span(), runtime));
    }

    pub async fn finished(&self) {
        self.effects.running.wait().await;
        self.releases.wait().await;
    }

    pub async fn shutdown(&self) {
        self.effects.closed.cancel();
        self.effects.running.wait().await;
    }

    // --- [ANSWERS]

    async fn silent(&self) -> DockerError {
        const SILENCE: Duration = Duration::from_mins(1);
        loop {
            sleep(ANSWER_LIMIT).await;
            if let Err(silent) = self.answers(SILENCE).await {
                break silent;
            }
        }
    }

    async fn answers(&self, within: Duration) -> Result<(), DockerError> {
        let (deadline, limit) = (Instant::now() + within, if within.is_zero() { ANSWER_LIMIT } else { within.min(ANSWER_LIMIT) });
        let mut pauses = pin!(pauses(Duration::from_secs(1)));
        loop {
            match self.ping(limit).await {
                Err(failure) if failure.is_disconnected() && Instant::now() < deadline => pauses.next().await.unwrap_or_default(),
                answered => break answered,
            }
        }
    }

    pub async fn open_stream(&self) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, DockerError> { self.connector.open().await.map_err(DockerError::from) }

    async fn ping(&self, limit: Duration) -> Result<(), DockerError> {
        match within(limit, "ping", self.api.ping()).await {
            Err(failure) if failure.status().is_none() || failure.is_disconnected() => Err(failure),
            Ok(_) | Err(_) => Ok(()),
        }
    }

    pub async fn daemon(&self) -> Result<Daemon, DockerError> {
        let (platform, info, bridge) = future::join3(self.platform(), self.api.info(), self.network("bridge")).await;
        let (platform, info) = (platform?, info?);
        let id = identity(info.id.clone())?;
        let gateway = match (self.host(), info.operating_system.as_deref()) {
            (Host::VirtualMachine(_), _) | (_, Some("Docker Desktop" | "OrbStack")) => Gateway::Native,
            _ => gateway(bridge?)?,
        };
        let containerd = info.driver_status.iter().flatten().any(|pair| *pair == ["driver-type", "io.containerd.snapshotter.v1"]);
        containerd.ok_or_else(|| DockerError::ImageStore { driver: info.driver.clone().unwrap_or_default() })?;
        Ok(Daemon { id, platform, gateway, info })
    }

    pub async fn daemon_id(&self) -> Result<String, DockerError> { identity(self.api.info().await?.id) }

    pub(crate) async fn platform(&self) -> Result<Platform, DockerError> {
        let version = self.api.version().await?;
        let (os, architecture) = version.os.zip(version.arch).ok_or_else(|| DockerError::missing("daemon platform"))?;
        Ok(platforms::new(os.as_str().into(), architecture.as_str().into(), None))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn awaited_tasks() -> TaskTracker {
    let tasks = TaskTracker::new();
    tasks.close();
    tasks
}

fn identity(id: Option<String>) -> Result<String, DockerError> { id.filter(|id| !id.is_empty()).ok_or_else(|| DockerError::missing("daemon ID")) }

fn gateway(bridge: Option<NetworkInspect>) -> Result<Gateway, DockerError> {
    let addresses = bridge.and_then(|network| network.ipam?.config).into_iter().flatten().filter_map(|config| config.gateway);
    let read = |address: String| address.parse::<IpAddr>().map_err(|source| DockerError::malformed(format!("address `{address}` of the bridge network"), source));
    addresses.map(read).process_results(|parsed| parsed.min_by_key(IpAddr::is_ipv6).map_or(Gateway::Native, Gateway::Bridge))
}

pub(crate) fn joined<T>(task: Result<T, tokio::task::JoinError>) -> Result<T, DockerError> { task.map_err(|source| io::Error::from(source).into()) }

pub(crate) fn pauses(longest: Duration) -> impl Stream<Item = ()> {
    let delays = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(longest).with_jitter().without_max_times().build();
    stream::iter(delays).then(sleep)
}

pub(crate) async fn within<T, E: Into<DockerError>>(limit: Duration, subject: &str, work: impl Future<Output = Result<T, E>>) -> Result<T, DockerError> {
    timeout(limit, work).await.map_err(|source| DockerError::TimedOut { subject: subject.to_owned(), source })?.map_err(E::into)
}

pub(crate) async fn run_bounded<T>(attempts: Vec<impl Future<Output = Result<T, DockerError>>>, bound: NonZero<usize>) -> Result<Vec<T>, NEVec<DockerError>> {
    stream::iter(attempts).buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>().ok()
}

pub(crate) fn filters(key: &str, values: Vec<String>) -> HashMap<String, Vec<String>> { HashMap::from([(key.to_owned(), values)]) }

pub(crate) fn warn(subject: &str, warnings: impl IntoIterator<Item = String>) {
    warnings.into_iter().filter(|warning| !warning.is_empty()).for_each(|warning| tracing::warn!(subject, warning, "Docker answered with a warning"));
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::hosts::Host;
