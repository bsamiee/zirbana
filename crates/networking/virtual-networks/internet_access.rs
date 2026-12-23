use std::collections::BTreeSet;

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[display("{protocol} {port} from {source}")]
pub struct IngressRule {
    pub protocol: Protocol,
    pub port: u16,
    pub source: IpNet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, derive_more::FromStr)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Protocol {
    Tcp,
    Udp,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InternetAccess {
    pub ready: bool,
    pub ingress: BTreeSet<IngressRule>,
    pub unmanaged: BTreeSet<IngressRule>,
}

impl InternetAccess {
    #[must_use]
    pub fn matches(&self, ingress: &BTreeSet<IngressRule>) -> bool {
        self.ready && self.ingress.is_subset(ingress) && ingress.iter().all(|rule| self.ingress.contains(rule) || self.unmanaged.contains(rule))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks {
    pub async fn internet_access(&self, network: Option<&Network>, spec: &NetworkSpec, owner: &str) -> Result<Option<InternetAccess>, ProviderError> {
        match (self, network) {
            #[cfg(feature = "aws")]
            (Self::Aws(networks), Some(network)) => networks.internet_access(network, spec, owner).await.map(Some),
            #[cfg(feature = "azure")]
            (Self::Azure(networks), Some(network)) => networks.internet_access(network, spec, owner).await.map(Some),
            #[cfg(feature = "digitalocean")]
            (Self::Digitalocean(_), _) => Ok(None),
            #[cfg(feature = "google")]
            (Self::Google(networks), Some(network)) => networks.internet_access(network, spec, owner).await.map(Some),
            (_, None) => Ok(Some(InternetAccess::default())),
        }
    }

    pub async fn enable_internet_access(&self, network: &Network, spec: &NetworkSpec, ingress: &BTreeSet<IngressRule>, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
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
