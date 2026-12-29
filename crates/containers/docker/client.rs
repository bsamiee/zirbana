use core::{error::Error, net::IpAddr, time::Duration};
use std::{io, sync::Arc};

use bollard::models::{NetworkInspect, SystemInfo};
use futures::{future, future::BoxFuture};
use itertools::Itertools;
use oci_spec::image::Platform;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;
use tokio::{runtime::Handle, time::timeout};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::Instrument;
use zirbana_registry::platforms;

use self::transport::{Connector, RequestPolicy};
use crate::errors::DockerError;

// --- [MODULES] -------------------------------------------------------------------------

pub mod hosts;
mod transport;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gateway {
    Bridge(IpAddr),
    Native,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Daemon {
    pub platform: Platform,
    pub gateway: Gateway,
    pub info: SystemInfo,
}

#[derive(Debug, Clone)]
pub struct Docker {
    api: bollard::Docker,
    connector: Connector,
    requests: Arc<RequestPolicy>,
    identity: Arc<tokio::sync::OnceCell<String>>,
    closed: CancellationToken,
    effects: TaskTracker,
    releases: TaskTracker,
}

impl Docker {
    pub fn connect(host: Host) -> Result<Self, DockerError> {
        let (connector, effects, releases) = (Connector::new(host), TaskTracker::new(), TaskTracker::new());
        [&effects, &releases].into_iter().for_each(|tracker| _ = tracker.close());
        Ok(Self { api: transport::connect(connector.clone())?, connector, requests: Arc::default(), identity: Arc::default(), closed: CancellationToken::new(), effects, releases })
    }

    #[must_use]
    pub const fn api(&self) -> &bollard::Docker { &self.api }

    #[must_use]
    pub const fn host(&self) -> &Host { &self.connector.host }

    #[must_use]
    pub fn fenced(self, fence: impl Fn() -> BoxFuture<'static, Result<(), Box<dyn Error + Send + Sync>>> + Send + Sync + 'static) -> Self {
        let requests = RequestPolicy { fence: Some(Arc::new(fence)), ..(*self.requests).clone() };
        self.with_request_policy(requests)
    }

    pub(crate) fn unfenced(&self) -> Self { self.clone().with_request_policy(RequestPolicy { fence: None, ..(*self.requests).clone() }) }

    #[must_use]
    pub fn with_request_timeout(self, limit: Duration) -> Self {
        let requests = RequestPolicy { timeout: Some(limit), ..(*self.requests).clone() };
        self.with_request_policy(requests)
    }

    pub(crate) fn request_timeout(&self) -> Option<Duration> { self.requests.timeout }

    pub(crate) fn notify_on_headers(&self, accepted: Arc<Notify>) -> Self { self.clone().with_request_policy(RequestPolicy { accepted: Some(accepted), ..(*self.requests).clone() }) }

    fn with_request_policy(self, requests: RequestPolicy) -> Self {
        let requests = Arc::new(requests);
        let sent = Arc::clone(&requests);
        let api = self.api.with_request_modifier(move |mut request| {
            request.extensions_mut().insert(Arc::clone(&sent));
            request
        });
        Self { api, requests, ..self }
    }

    pub(crate) async fn finishing<T, E>(&self, effect: BoxFuture<'static, Result<T, E>>) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<DockerError> + Send + 'static,
    {
        let closed = self.closed.clone();
        let finishing = async move {
            tokio::select! {
                biased;
                () = closed.cancelled() => Err(DockerError::from(io::Error::from(io::ErrorKind::Interrupted)).into()),
                done = effect => done,
            }
        };
        joined(self.effects.spawn(finishing.in_current_span()).await)?
    }

    pub fn release_later(&self, runtime: &Handle, release: impl Future<Output = ()> + Send + 'static) {
        let (effects, closed) = (self.effects.clone(), self.closed.clone());
        let releasing = async move {
            effects.wait().await;
            release.await;
        };
        let tracked = async move { _ = closed.run_until_cancelled(releasing).await };
        drop(self.releases.spawn_on(tracked.in_current_span(), runtime));
    }

    pub async fn finished(&self) {
        self.effects.wait().await;
        self.releases.wait().await;
    }

    pub async fn shutdown(&self) {
        self.closed.cancel();
        self.finished().await;
    }

    pub async fn open_stream(&self) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, DockerError> { self.connector.open().await.map_err(DockerError::from) }

    pub async fn daemon(&self) -> Result<Daemon, DockerError> {
        let (platform, info, bridge) = future::join3(self.platform(), self.api.info(), self.network("bridge")).await;
        let (platform, info) = (platform?, info?);
        if let Some(id) = info.id.as_ref().filter(|id| !id.is_empty()) {
            drop(self.identity.set(id.clone()));
        }
        let gateway = match (self.host(), info.operating_system.as_deref()) {
            (Host::VirtualMachine(_), _) | (_, Some("Docker Desktop" | "OrbStack")) => Gateway::Native,
            _ => gateway(bridge?)?,
        };
        let containerd = info.driver_status.iter().flatten().any(|pair| *pair == ["driver-type", "io.containerd.snapshotter.v1"]);
        containerd.ok_or_else(|| DockerError::ImageStore { driver: info.driver.clone().unwrap_or_default() })?;
        Ok(Daemon { platform, gateway, info })
    }

    pub(crate) async fn daemon_id(&self) -> Result<&str, DockerError> {
        let id = self.identity.get_or_try_init(async || self.api.info().await?.id.filter(|id| !id.is_empty()).ok_or_else(|| DockerError::missing("daemon ID"))).await?;
        Ok(id)
    }

    pub(crate) async fn platform(&self) -> Result<Platform, DockerError> {
        let version = self.api.version().await?;
        let (os, architecture) = version.os.zip(version.arch).ok_or_else(|| DockerError::missing("daemon platform"))?;
        Ok(platforms::new(os.as_str().into(), architecture.as_str().into(), None))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn gateway(bridge: Option<NetworkInspect>) -> Result<Gateway, DockerError> {
    let addresses = bridge.and_then(|network| network.ipam?.config).into_iter().flatten().filter_map(|config| config.gateway);
    let read = |address: String| address.parse::<IpAddr>().map_err(|source| DockerError::malformed(format!("address `{address}` of the bridge network"), source));
    addresses.map(read).process_results(|parsed| parsed.min_by_key(IpAddr::is_ipv6).map_or(Gateway::Native, Gateway::Bridge))
}

pub(crate) fn joined<T>(task: Result<T, tokio::task::JoinError>) -> Result<T, DockerError> { task.map_err(|source| io::Error::from(source).into()) }

pub(crate) async fn within<T, E: Into<DockerError>>(limit: Duration, subject: &str, work: impl Future<Output = Result<T, E>>) -> Result<T, DockerError> {
    timeout(limit, work).await.map_err(|source| DockerError::TimedOut { subject: subject.to_owned(), source })?.map_err(E::into)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::hosts::Host;
