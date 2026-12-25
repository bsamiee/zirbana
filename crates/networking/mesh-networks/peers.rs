use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::join_all;
use ipnet::IpNet;
use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Observation, Owner, Provider, ProviderError, Refusal, Resource, Standing, Supplier};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PEERS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Routes {
    pub advertised: BTreeSet<IpNet>,
    pub enabled: BTreeSet<IpNet>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Peer {
    pub addresses: BTreeSet<IpAddr>,
    pub groups: BTreeSet<String>,
    pub connected: Option<bool>,
    pub approved: bool,
    pub expires: Option<Timestamp>,
    pub routes: Option<Routes>,
}

impl Resource for Peer {
    type Change<'input> = BTreeMap<IpNet, bool>;
    type Request<'input> = ();

    fn compare(found: &Observation<Self>, change: &BTreeMap<IpNet, bool>, _: Provider) -> Standing {
        match &found.observed.routes {
            None => Standing::Refused(Refusal::Unsupported("the control plane tells this login no routes of the peer")),
            Some(routes) if change.iter().all(|(route, enabled)| routes.enabled.contains(&route.trunc()) == *enabled) => Standing::Settled,
            Some(_) => Standing::Differs,
        }
    }
}

// --- [ENROLLMENT]

#[derive(Debug, Clone, Copy)]
pub struct EnrollmentKeySpec<'key> {
    pub request: Uuid,
    pub description: &'key str,
    pub groups: &'key BTreeSet<String>,
    pub lifetime: Duration,
    pub ephemeral: bool,
}

impl EnrollmentKeySpec<'_> {
    #[must_use]
    pub fn name(&self) -> String { Owner::name(self.description, self.request) }

    pub fn seconds(&self, provider: Provider) -> Result<NonZero<u64>, ProviderError> {
        NonZero::new(self.lifetime.as_secs()).ok_or_else(|| provider.refuse(self.name(), "an enrollment key needs a lifetime of a second or more"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct EnrollmentKey {
    pub id: String,
    pub name: String,
    pub expires: Option<Timestamp>,
    pub usable: bool,
}

#[derive(Debug, Deserialize)]
pub struct IssuedKey {
    pub id: String,
    pub expires: Timestamp,
    #[serde(rename = "key")]
    pub secret: SecretString,
}

#[async_trait]
pub trait Peers: Supplier<Peer> {
    async fn enrollment_keys(&self) -> Result<Vec<EnrollmentKey>, ProviderError>;

    async fn issue_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<IssuedKey, ProviderError>;

    async fn revoke_key(&self, id: &str) -> Result<(), ProviderError>;

    async fn create_enrollment_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<IssuedKey, ProviderError> {
        spec.seconds(self.provider())?;
        self.delete_enrollment_keys(spec.request).await?;
        self.issue_key(spec).await
    }

    async fn delete_enrollment_keys(&self, request: Uuid) -> Result<Vec<EnrollmentKey>, ProviderError> {
        let mark = request.simple().to_string();
        let held = self.enrollment_keys().await?.into_iter().filter(|key| key.name.ends_with(&mark)).collect::<Vec<_>>();
        let revoked = join_all(held.iter().map(|key| self.revoke_key(&key.id))).await.into_iter().collect::<Result<(), _>>();
        match revoked {
            Err(error) if held.len() > 1 => Err(error.unconfirmed()),
            revoked => revoked.map(|()| held),
        }
    }
}
