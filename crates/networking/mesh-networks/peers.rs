use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Provider, ProviderError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub struct Peer {
    pub name: String,
    pub id: String,
    pub addresses: BTreeSet<IpAddr>,
    pub connected: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct EnrollmentKey {
    pub id: String,
    pub expires: Timestamp,
    #[serde(rename = "key")]
    pub secret: SecretString,
}

#[derive(Debug, Clone, Copy)]
pub struct EnrollmentKeySpec<'key> {
    pub description: &'key str,
    pub groups: &'key BTreeSet<String>,
    pub lifetime: Duration,
    pub ephemeral: bool,
}

impl EnrollmentKeySpec<'_> {
    pub(crate) fn seconds(&self, provider: Provider) -> Result<NonZero<u64>, ProviderError> {
        let seconds = self.lifetime.as_secs().saturating_add(u64::from(self.lifetime.subsec_nanos() != 0));
        NonZero::new(seconds).ok_or_else(|| ProviderError::configuration(provider, self.description, "an enrollment key needs a lifetime"))
    }
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Peers {
    #[cfg(feature = "netbird")]
    Netbird(crate::netbird::Client),
    #[cfg(feature = "tailscale")]
    Tailscale(crate::tailscale::Tailnet),
}

macro_rules! dispatch {
    ($peers:expr, $provider:ident => $operation:expr) => {
        match $peers {
            #[cfg(feature = "netbird")]
            Peers::Netbird($provider) => $operation,
            #[cfg(feature = "tailscale")]
            Peers::Tailscale($provider) => $operation,
        }
    };
}

impl Peers {
    pub async fn list(&self) -> Result<BTreeSet<Peer>, ProviderError> { dispatch!(self, provider => provider.list().await) }

    pub async fn delete(&self, id: &str) -> Result<(), ProviderError> { dispatch!(self, provider => provider.delete_peer(id).await) }

    pub async fn create_enrollment_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<EnrollmentKey, ProviderError> { dispatch!(self, provider => provider.create_key(spec).await) }

    pub async fn delete_enrollment_key(&self, id: &str) -> Result<(), ProviderError> { dispatch!(self, provider => provider.delete_key(id).await) }
}
