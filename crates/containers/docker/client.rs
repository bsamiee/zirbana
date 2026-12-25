pub mod hosts;
mod transport;

use core::error::Error;
use core::net::IpAddr;
use core::time::Duration;
use std::io;
use std::sync::Arc;

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::models::{NetworkInspect, SystemInfo};
use futures::future::BoxFuture;
use futures::{Stream, StreamExt, future, stream};
use oci_spec::image::Platform;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{sleep, timeout};
use tokio_util::task::TaskTracker;
use tracing::Instrument;
use zirbana_registry::platforms;

pub use self::hosts::Host;
use self::transport::{Dialer, Terms};
use crate::errors::DockerError;

// --- [VALUES] --------------------------------------------------------------------------

pub const AUTHORITY: &str = "api.moby.localhost";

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
    terms: Terms,
    effects: TaskTracker,
}

impl Docker {
    pub fn connect(host: Host) -> Result<Self, DockerError> {
        let (dialer, effects) = (Dialer::new(host), TaskTracker::new());
        effects.close();
        Ok(Self { api: transport::connect(dialer.clone())?, dialer, terms: Terms::default(), effects })
    }

    #[must_use]
    pub const fn api(&self) -> &bollard::Docker { &self.api }

    #[must_use]
    pub const fn host(&self) -> &Host { &self.dialer.host }

    pub(crate) fn allows_idle(&self) -> bool { self.dialer.allows_idle() }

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
        let sent = terms.clone();
        let api = self.api.with_request_modifier(move |mut request| {
            request.extensions_mut().insert(sent.clone());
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

    pub async fn finished(&self) { self.effects.wait().await; }

    pub async fn open_stream(&self) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, DockerError> { Ok(self.dialer.dial().await?) }

    pub async fn daemon(&self) -> Result<Daemon, DockerError> {
        let bridge = async {
            match self.host() {
                Host::VirtualMachine(_) => Ok(Gateway::Native),
                _ => gateway(self.network("bridge").await?),
            }
        };
        let (platform, info, bridge) = future::join3(self.platform(), self.api.info(), bridge).await;
        let (platform, info) = (platform?, info?);
        let gateway = match info.operating_system.as_deref() {
            Some("Docker Desktop" | "OrbStack") => Gateway::Native,
            _ => bridge?,
        };
        let containerd = info.driver_status.iter().flatten().any(|pair| *pair == ["driver-type", "io.containerd.snapshotter.v1"]);
        containerd.ok_or_else(|| DockerError::ImageStore { driver: info.driver.clone().unwrap_or_default() })?;
        Ok(Daemon { platform, gateway, info })
    }

    pub(crate) async fn identity(&self) -> Result<Option<String>, DockerError> { Ok(self.api.info().await?.id) }

    pub(crate) async fn platform(&self) -> Result<Platform, DockerError> {
        let version = self.api.version().await?;
        let stated = |value: Option<String>| value.filter(|text| !text.is_empty());
        let (os, architecture) = stated(version.os).zip(stated(version.arch)).ok_or_else(|| DockerError::missing("daemon platform"))?;
        Ok(platforms::new(os.as_str().into(), architecture.as_str().into(), None))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn gateway(bridge: Option<NetworkInspect>) -> Result<Gateway, DockerError> {
    let configs = bridge.and_then(|network| network.ipam?.config).into_iter().flatten();
    let addresses = configs
        .filter_map(|config| config.gateway)
        .filter(|stated| !stated.is_empty())
        .map(|stated| stated.parse::<IpAddr>().map_err(|source| DockerError::malformed(format!("address `{stated}` of the bridge network"), source)))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(addresses.into_iter().min_by_key(IpAddr::is_ipv6).map_or(Gateway::Native, Gateway::Bridge))
}

pub(crate) fn joined<T>(task: Result<T, tokio::task::JoinError>) -> Result<T, DockerError> { task.map_err(|source| io::Error::from(source).into()) }

pub(crate) async fn within<T, E: Into<DockerError>>(limit: Duration, subject: &str, work: impl Future<Output = Result<T, E>>) -> Result<T, DockerError> {
    timeout(limit, work).await.map_err(|source| DockerError::TimedOut { subject: subject.to_owned(), source })?.map_err(E::into)
}

pub(crate) fn pauses(longest: Duration) -> impl Stream<Item = ()> {
    let delays = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(longest).with_jitter().without_max_times().build();
    stream::iter(delays).then(sleep)
}
