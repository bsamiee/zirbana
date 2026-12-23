use core::fmt::Debug;
use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use derive_more::Deref;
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
    pub scope: Scope,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub struct Scope {
    pub provider: Provider,
    pub network: String,
}

impl Scope {
    #[cfg(any(feature = "netbird", feature = "tailscale"))]
    pub(crate) fn resource<'identity>(&self, scope: &Self, id: &'identity str) -> Result<&'identity str, ProviderError> {
        (scope == self).then_some(id).ok_or_else(|| ProviderError::configuration(self.provider, id, "the resource belongs to another mesh network"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct EnrollmentId {
    pub id: String,
    pub scope: Scope,
}

#[derive(Debug)]
pub struct EnrollmentKey {
    pub identity: EnrollmentId,
    pub expires: Timestamp,
    pub secret: SecretString,
}

#[cfg(any(feature = "netbird", feature = "tailscale"))]
#[derive(Deserialize)]
pub(crate) struct IssuedKey {
    id: String,
    expires: Timestamp,
    key: SecretString,
}

#[cfg(any(feature = "netbird", feature = "tailscale"))]
impl IssuedKey {
    pub(crate) fn issued(self, scope: &Scope) -> EnrollmentKey { EnrollmentKey { identity: EnrollmentId { id: self.id, scope: scope.clone() }, expires: self.expires, secret: self.key } }
}

#[derive(Debug, Clone, Copy)]
pub struct EnrollmentKeySpec<'key> {
    pub description: &'key str,
    pub groups: &'key BTreeSet<String>,
    pub lifetime: Duration,
    pub ephemeral: bool,
}

impl EnrollmentKeySpec<'_> {
    pub fn seconds(&self, provider: Provider) -> Result<NonZero<u64>, ProviderError> {
        let seconds = self.lifetime.as_secs().saturating_add(u64::from(self.lifetime.subsec_nanos() != 0));
        NonZero::new(seconds).ok_or_else(|| ProviderError::configuration(provider, self.description, "an enrollment key needs a lifetime"))
    }
}

#[async_trait(?Send)]
pub trait MeshProvider: Debug + Send + Sync {
    async fn list(&self) -> Result<BTreeSet<Peer>, ProviderError>;
    async fn delete(&self, peer: &Peer) -> Result<(), ProviderError>;
    async fn create_enrollment_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<EnrollmentKey, ProviderError>;
    async fn delete_enrollment_key(&self, key: &EnrollmentId) -> Result<(), ProviderError>;
}

#[derive(Debug, Clone, Deref)]
pub struct Peers(Arc<dyn MeshProvider>);

impl<P: MeshProvider + 'static> From<P> for Peers {
    fn from(provider: P) -> Self { Self(Arc::new(provider)) }
}
