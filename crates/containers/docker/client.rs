pub mod hosts;
#[cfg(feature = "ssh")]
mod ssh;
pub(crate) mod transport;

use core::net::{IpAddr, Ipv4Addr};
use core::time::Duration;
use std::io;

use bollard::models::{NetworkInspect, SystemInfo, SystemVersion};
use futures::future;
use ipnet::Ipv4Net;
use oci_spec::image::Platform;
use tokio::io::{AsyncRead, AsyncWrite};

pub use self::hosts::Host;
use self::transport::Dialer;
use crate::errors::{DockerError, found};
use crate::images::ImageStore;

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
    pub store: ImageStore,
    pub gateway: Gateway,
    pub insecure_loopback: bool,
    pub info: SystemInfo,
    pub version: SystemVersion,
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
        Ok(Self { api: transport::connect(dialer.clone())?, dialer })
    }

    #[must_use]
    pub const fn api(&self) -> &bollard::Docker { &self.api }

    #[must_use]
    pub const fn host(&self) -> &Host { &self.dialer.host }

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
                _ => gateway(found(self.api.inspect_network("bridge", None).await)?),
            }
        };
        let (version, info, bridge) = future::join3(self.api.version(), self.api.info(), bridge).await;
        let (version, info) = (version?, info?);
        let gateway = if matches!(info.operating_system.as_deref(), Some("Docker Desktop" | "OrbStack")) { Gateway::Native } else { bridge? };
        let platform = platform(&version)?;
        let store = ImageStore::from(&info);
        let insecure = info.registry_config.as_ref().and_then(|config| config.insecure_registry_cidrs.as_deref()).unwrap_or_default();
        let insecure_loopback = insecure.iter().filter_map(|cidr| cidr.parse::<Ipv4Net>().ok()).any(|network| network.contains(&Ipv4Addr::LOCALHOST));
        Ok(Daemon { platform, store, gateway, insecure_loopback, info, version })
    }

    pub(crate) async fn platform(&self) -> Result<Platform, DockerError> { platform(&self.api.version().await?) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn platform(version: &SystemVersion) -> Result<Platform, DockerError> {
    let stated = |value: &Option<String>| value.clone().filter(|text| !text.is_empty());
    let (os, architecture) = stated(&version.os).zip(stated(&version.arch)).ok_or_else(|| DockerError::missing("daemon platform"))?;
    let mut platform = Platform::default();
    platform.set_os(os.as_str().into()).set_architecture(architecture.as_str().into());
    Ok(platform)
}

fn gateway(bridge: Option<NetworkInspect>) -> Result<Gateway, DockerError> {
    let configs = bridge.and_then(|network| network.ipam?.config).into_iter().flatten();
    let addresses = configs
        .filter_map(|config| config.gateway)
        .filter(|stated| !stated.is_empty())
        .map(|stated| stated.parse::<IpAddr>().map_err(|source| DockerError::Address { subject: "network bridge".to_owned(), source }))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(addresses.into_iter().min_by_key(IpAddr::is_ipv6).map_or(Gateway::Native, Gateway::Bridge))
}

pub(crate) fn joined<T>(task: Result<T, tokio::task::JoinError>) -> Result<T, DockerError> { task.map_err(|source| io::Error::from(source).into()) }
