pub mod hosts;
mod transport;

use core::error::Error;
use core::net::IpAddr;
use core::time::Duration;
use std::io;
use std::sync::Arc;

use bollard::models::{NetworkInspect, SystemInfo};
use futures::future;
use futures::future::BoxFuture;
use oci_spec::image::Platform;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::runtime::Handle;
use tokio::time::timeout;
use tokio_util::task::TaskTracker;
use tracing::Instrument;
use zirbana_registry::platforms;

pub use self::hosts::Host;
use self::transport::{Dialer, Terms};
use crate::errors::DockerError;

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
    dialer: Dialer,
    terms: Arc<Terms>,
    effects: TaskTracker,
    releases: TaskTracker,
}

impl Docker {
    pub fn connect(host: Host) -> Result<Self, DockerError> {
        let (dialer, effects, releases) = (Dialer::new(host), TaskTracker::new(), TaskTracker::new());
        [&effects, &releases].into_iter().for_each(|tracker| _ = tracker.close());
        Ok(Self { api: transport::connect(dialer.clone())?, dialer, terms: Arc::default(), effects, releases })
    }

    #[must_use]
    pub const fn api(&self) -> &bollard::Docker { &self.api }

    #[must_use]
    pub const fn host(&self) -> &Host { &self.dialer.host }

    #[must_use]
    pub fn fenced(self, fence: impl Fn() -> BoxFuture<'static, Result<(), Box<dyn Error + Send + Sync>>> + Send + Sync + 'static) -> Self {
        let terms = Terms { limit: self.terms.limit, fence: Some(Arc::new(fence)) };
        self.on(terms)
    }

    pub(crate) fn unfenced(&self) -> Self { self.clone().on(Terms { limit: self.terms.limit, fence: None }) }

    #[must_use]
    pub fn with_request_timeout(self, limit: Duration) -> Self {
        let terms = Terms { limit: Some(limit), fence: self.terms.fence.clone() };
        self.on(terms)
    }

    fn on(self, terms: Terms) -> Self {
        let terms = Arc::new(terms);
        let sent = Arc::clone(&terms);
        let api = self.api.with_request_modifier(move |mut request| {
            request.extensions_mut().insert(Arc::clone(&sent));
            request
        });
        Self { api, terms, ..self }
    }

    pub(crate) async fn finishing<T, E>(&self, effect: BoxFuture<'static, Result<T, E>>) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<DockerError> + Send + 'static,
    {
        joined(self.effects.spawn(effect.in_current_span()).await)?
    }

    pub fn release_later(&self, runtime: &Handle, release: impl Future<Output = ()> + Send + 'static) {
        let effects = self.effects.clone();
        let releasing = async move {
            effects.wait().await;
            release.await;
        };
        drop(self.releases.spawn_on(releasing.in_current_span(), runtime));
    }

    pub async fn finished(&self) {
        self.effects.wait().await;
        self.releases.wait().await;
    }

    pub async fn open_stream(&self) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, DockerError> { Ok(self.dialer.dial().await?) }

    pub async fn daemon(&self) -> Result<Daemon, DockerError> {
        let (platform, info, bridge) = future::join3(self.platform(), self.api.info(), self.network("bridge")).await;
        let (platform, info) = (platform?, info?);
        let gateway = match (self.host(), info.operating_system.as_deref()) {
            (Host::VirtualMachine(_), _) | (_, Some("Docker Desktop" | "OrbStack")) => Gateway::Native,
            _ => gateway(bridge?)?,
        };
        let containerd = info.driver_status.iter().flatten().any(|pair| *pair == ["driver-type", "io.containerd.snapshotter.v1"]);
        containerd.ok_or_else(|| DockerError::ImageStore { driver: info.driver.clone().unwrap_or_default() })?;
        Ok(Daemon { platform, gateway, info })
    }

    pub(crate) async fn platform(&self) -> Result<Platform, DockerError> {
        let version = self.api.version().await?;
        let (os, architecture) = version.os.zip(version.arch).ok_or_else(|| DockerError::missing("daemon platform"))?;
        Ok(platforms::new(os.as_str().into(), architecture.as_str().into(), None))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn gateway(bridge: Option<NetworkInspect>) -> Result<Gateway, DockerError> {
    let stated = bridge.and_then(|network| network.ipam?.config).into_iter().flatten().filter_map(|config| config.gateway);
    let read = |address: String| address.parse::<IpAddr>().map_err(|source| DockerError::malformed(format!("address `{address}` of the bridge network"), source));
    let addresses = stated.map(read).collect::<Result<Vec<_>, _>>()?;
    Ok(addresses.into_iter().min_by_key(IpAddr::is_ipv6).map_or(Gateway::Native, Gateway::Bridge))
}

pub(crate) fn joined<T>(task: Result<T, tokio::task::JoinError>) -> Result<T, DockerError> { task.map_err(|source| io::Error::from(source).into()) }

pub(crate) async fn within<T, E: Into<DockerError>>(limit: Duration, subject: &str, work: impl Future<Output = Result<T, E>>) -> Result<T, DockerError> {
    timeout(limit, work).await.map_err(|source| DockerError::TimedOut { subject: subject.to_owned(), source })?.map_err(E::into)
}
