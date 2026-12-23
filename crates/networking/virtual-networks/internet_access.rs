use std::collections::BTreeSet;

use async_trait::async_trait;
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Operation, ProviderError};

use crate::networks::{Network, NetworkSpec, Networks};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait(?Send)]
pub trait IngressProvider {
    async fn internet_access(&self, network: &Network, spec: &NetworkSpec, owner: &str) -> Result<InternetAccess, ProviderError>;

    async fn open(&self, network: &Network, spec: &NetworkSpec, ingress: &BTreeSet<IngressRule>, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn close(&self, network: &Network, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[display("{protocol} {port} from {source}")]
pub struct IngressRule {
    pub protocol: Protocol,
    pub port: u16,
    pub source: IpNet,
}

impl IngressRule {
    fn canonical(self) -> Self { Self { source: self.source.trunc(), ..self } }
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
        let desired = ingress.iter().copied().map(IngressRule::canonical).collect();
        self.ready && self.ingress.is_subset(&desired) && desired.iter().all(|rule| self.ingress.contains(rule) || self.unmanaged.contains(rule))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks {
    pub async fn internet_access(&self, network: Option<&Network>, spec: &NetworkSpec, owner: &str) -> Result<InternetAccess, ProviderError> {
        match network {
            Some(network) => self.0.internet_access(network, spec, owner).await,
            None => Ok(InternetAccess::default()),
        }
    }

    pub async fn enable_internet_access(&self, network: &Network, spec: &NetworkSpec, ingress: &BTreeSet<IngressRule>, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let ingress = ingress.iter().copied().map(IngressRule::canonical).collect();
        self.0.open(network, spec, &ingress, owner, request).await
    }
}
