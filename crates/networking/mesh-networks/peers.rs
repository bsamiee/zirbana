use core::net::IpAddr;
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use zirbana_accounts::ProviderError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub struct Peer {
    pub name: String,
    pub id: String,
    pub addresses: BTreeSet<IpAddr>,
    pub connected: Option<bool>,
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Peers {
    #[cfg(feature = "netbird")]
    Netbird(crate::netbird::Client),
    #[cfg(feature = "tailscale")]
    Tailscale(crate::tailscale::Tailnet),
}

impl Peers {
    pub async fn list(&self) -> Result<BTreeSet<Peer>, ProviderError> {
        match self {
            #[cfg(feature = "netbird")]
            Self::Netbird(client) => client.peers().await,
            #[cfg(feature = "tailscale")]
            Self::Tailscale(tailnet) => tailnet.peers().await,
        }
    }

    pub async fn delete(&self, id: &str) -> Result<(), ProviderError> {
        match self {
            #[cfg(feature = "netbird")]
            Self::Netbird(client) => client.delete_peer(id).await,
            #[cfg(feature = "tailscale")]
            Self::Tailscale(tailnet) => tailnet.delete_peer(id).await,
        }
    }
}
