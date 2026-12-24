pub mod hosts;
#[cfg(feature = "ssh")]
mod ssh;
pub(crate) mod transport;

use core::net::IpAddr;
use core::time::Duration;
use std::io;

use bollard::models::{NetworkInspect, SystemInfo};
use futures::future;
use oci_spec::image::Platform;
use tokio::io::{AsyncRead, AsyncWrite};

pub use self::hosts::Host;
use self::transport::Dialer;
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
}

impl Docker {
    pub fn connect(host: Host) -> Result<Self, DockerError> {
        let dialer = Dialer {
            host,
            #[cfg(feature = "ssh")]
            channels: ssh::Channels::default(),
        };
        Ok(Self { api: transport::connect(&dialer)?, dialer })
    }

    #[must_use]
    pub const fn api(&self) -> &bollard::Docker { &self.api }

    #[must_use]
    pub const fn host(&self) -> &Host { &self.dialer.host }

    #[cfg(feature = "ssh")]
    pub(crate) fn allows_idle(&self) -> bool {
        match self.host() {
            Host::Socket(_) | Host::VirtualMachine(_) => true,
            Host::Ssh(_) => self.dialer.channels.allows_idle(),
        }
    }

    #[cfg(not(feature = "ssh"))]
    pub(crate) const fn allows_idle(&self) -> bool { matches!(self.host(), Host::Socket(_) | Host::VirtualMachine(_)) }

    #[must_use]
    pub fn with_request_timeout(self, limit: Duration) -> Self {
        let api = self.api.with_request_modifier(move |mut request| {
            request.extensions_mut().insert(limit);
            request
        });
        Self { api, ..self }
    }

    pub async fn open_stream(&self) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, DockerError> { self.dialer.dial().await }

    pub async fn daemon(&self) -> Result<Daemon, DockerError> {
        let bridge = async {
            match self.host() {
                Host::VirtualMachine(_) => Ok(Gateway::Native),
                _ => gateway(self.network("bridge").await?),
            }
        };
        let (platform, info, bridge) = future::join3(self.platform(), self.api.info(), bridge).await;
        let (platform, info) = (platform?, info?);
        let gateway = if matches!(info.operating_system.as_deref(), Some("Docker Desktop" | "OrbStack")) { Gateway::Native } else { bridge? };
        let containerd = info.driver_status.iter().flatten().any(|pair| *pair == ["driver-type", "io.containerd.snapshotter.v1"]);
        containerd.ok_or_else(|| DockerError::ImageStore { driver: info.driver.clone().unwrap_or_default() })?;
        Ok(Daemon { platform, gateway, info })
    }

    pub(crate) async fn platform(&self) -> Result<Platform, DockerError> {
        let version = self.api.version().await?;
        let stated = |value: Option<String>| value.filter(|text| !text.is_empty());
        let (os, architecture) = stated(version.os).zip(stated(version.arch)).ok_or_else(|| DockerError::missing("daemon platform"))?;
        let mut platform = Platform::default();
        platform.set_os(os.as_str().into()).set_architecture(architecture.as_str().into());
        Ok(platform)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn gateway(bridge: Option<NetworkInspect>) -> Result<Gateway, DockerError> {
    let configs = bridge.and_then(|network| network.ipam?.config).into_iter().flatten();
    let addresses = configs
        .filter_map(|config| config.gateway)
        .filter(|stated| !stated.is_empty())
        .map(|stated| stated.parse::<IpAddr>().map_err(|source| DockerError::malformed("address of the bridge network", source)))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(addresses.into_iter().min_by_key(IpAddr::is_ipv6).map_or(Gateway::Native, Gateway::Bridge))
}

pub(crate) fn joined<T>(task: Result<T, tokio::task::JoinError>) -> Result<T, DockerError> { task.map_err(|source| io::Error::from(source).into()) }
