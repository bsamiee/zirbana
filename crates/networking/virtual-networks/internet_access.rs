use std::collections::BTreeSet;

use ipnet::Ipv4Net;
use uuid::Uuid;
use zirbana_accounts::ProviderError;

use crate::networks::{Network, NetworkSpec, Networks};
use crate::operations::Operation;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "google")]
mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ingress {
    pub sources: BTreeSet<Ipv4Net>,
    pub tcp_ports: BTreeSet<u16>,
    pub udp_ports: BTreeSet<u16>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks {
    pub async fn enable_internet_access(&self, network: &Network, spec: &NetworkSpec, ingress: &Ingress, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(networks) => networks.enable_internet_access(network, spec, ingress, owner, request).await.map(|()| None),
            #[cfg(feature = "azure")]
            Self::Azure(networks) => networks.enable_internet_access(network, spec, ingress, owner, request).await,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => Ok(None),
            #[cfg(feature = "google")]
            Self::Google(networks) => networks.enable_internet_access(network, spec, ingress, owner, request).await,
        }
    }

    pub(crate) async fn disable_internet_access(&self, network: &Network, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(networks) => networks.disable_internet_access(network, owner, request).await.map(|()| None),
            #[cfg(feature = "azure")]
            Self::Azure(networks) => networks.disable_internet_access(network, owner, request).await,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => Ok(None),
            #[cfg(feature = "google")]
            Self::Google(networks) => networks.disable_internet_access(network, owner, request).await,
        }
    }
}
