use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use async_trait::async_trait;
use ipnet::IpNet;
use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Observation, Provider, ProviderError, Refusal, Resource, Standing, Supplier};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PEERS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Routes {
    pub advertised: BTreeSet<IpNet>,
    pub enabled: BTreeSet<IpNet>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Peer {
    pub addresses: BTreeSet<IpAddr>,
    pub connected: Option<bool>,
    pub routes: Option<Routes>,
}

impl Resource for Peer {
    type Change<'input> = BTreeSet<IpNet>;
    type Request<'input> = ();

    fn compare(found: &Observation<Self>, enabled: &BTreeSet<IpNet>, _: Provider) -> Standing {
        match &found.observed.routes {
            None => Standing::Refused(Refusal::Unsupported("the control plane enables no routes on a peer")),
            Some(routes) if enabled.iter().map(IpNet::trunc).collect::<BTreeSet<_>>() == routes.enabled => Standing::Settled,
            Some(_) => Standing::Differs,
        }
    }
}

// --- [ENROLLMENT]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct EnrollmentId {
    pub network: String,
    pub id: String,
}

#[derive(Debug)]
pub struct EnrollmentKey {
    pub identity: EnrollmentId,
    pub expires: Timestamp,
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
    pub fn seconds(&self, provider: Provider) -> Result<NonZero<u64>, ProviderError> {
        let seconds = self.lifetime.as_secs().saturating_add(u64::from(self.lifetime.subsec_nanos() != 0));
        NonZero::new(seconds).ok_or_else(|| provider.refuse(self.description, "an enrollment key needs a lifetime"))
    }
}

#[async_trait]
pub trait Peers: Supplier<Peer> {
    async fn create_enrollment_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<EnrollmentKey, ProviderError>;

    async fn delete_enrollment_key(&self, key: &EnrollmentId) -> Result<(), ProviderError>;
}

// --- [ANSWERS]

#[cfg(any(feature = "netbird", feature = "tailscale"))]
#[derive(Deserialize)]
pub(crate) struct IssuedKey {
    id: String,
    expires: Timestamp,
    key: SecretString,
}

#[cfg(any(feature = "netbird", feature = "tailscale"))]
impl IssuedKey {
    pub(crate) fn issued(self, network: &str) -> EnrollmentKey { EnrollmentKey { identity: EnrollmentId { network: network.to_owned(), id: self.id }, expires: self.expires, secret: self.key } }
}

#[cfg(any(feature = "netbird", feature = "tailscale"))]
impl EnrollmentId {
    pub(crate) fn within(&self, provider: Provider, network: &str) -> Result<&str, ProviderError> {
        (self.network == network).then_some(&*self.id).ok_or_else(|| provider.refuse(&self.id, "the enrollment key belongs to another mesh network"))
    }
}
