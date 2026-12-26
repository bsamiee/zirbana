use core::{net::IpAddr, num::NonZero, time::Duration};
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Routes {
    #[schemars(with = "BTreeSet<String>")]
    pub advertised: BTreeSet<IpNet>,
    #[schemars(with = "BTreeSet<String>")]
    pub enabled: BTreeSet<IpNet>,
}

impl Routes {
    #[must_use]
    pub fn after(&self, change: &BTreeMap<IpNet, bool>) -> BTreeSet<IpNet> {
        let changes = change.iter().map(|(range, enabled)| (range.trunc(), *enabled)).collect::<BTreeMap<_, _>>();
        let unchanged = self.enabled.iter().copied().filter(|range| !changes.contains_key(range));
        unchanged.chain(changes.iter().filter_map(|(&range, &enabled)| enabled.then_some(range))).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Peer {
    pub addresses: BTreeSet<IpAddr>,
    pub groups: BTreeSet<String>,
    pub connected: Option<bool>,
    pub approved: bool,
    #[schemars(with = "Option<String>")]
    pub expires: Option<Timestamp>,
    pub routes: Option<Routes>,
}

impl Resource for Peer {
    type Change<'input> = BTreeMap<IpNet, bool>;
    type Request<'input> = ();

    fn compare(found: &Observation<Self>, change: &BTreeMap<IpNet, bool>, _: Provider) -> Standing {
        match &found.observed.routes {
            None => Standing::Refused(Refusal::Unsupported("the control plane tells this login no routes of the peer")),
            Some(routes) if routes.after(change) == routes.enabled => Standing::Settled,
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

    async fn issue_key(&self, spec: &EnrollmentKeySpec<'_>, seconds: NonZero<u64>) -> Result<IssuedKey, ProviderError>;

    async fn revoke_key(&self, id: &str) -> Result<(), ProviderError>;

    async fn create_enrollment_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<IssuedKey, ProviderError> {
        let seconds = NonZero::new(spec.lifetime.as_secs()).ok_or_else(|| self.provider().refuse(spec.name(), "an enrollment key needs a lifetime of a second or more"))?;
        let revoked = self.delete_enrollment_keys(spec.request).await?;
        match self.issue_key(spec, seconds).await {
            Err(error) if !revoked.is_empty() => Err(error.unconfirmed()),
            result => result,
        }
    }

    async fn delete_enrollment_keys(&self, request: Uuid) -> Result<Vec<EnrollmentKey>, ProviderError> {
        let suffix = Owner::name("", request);
        let keys = self.enrollment_keys().await?.into_iter().filter(|key| key.name.ends_with(&suffix)).collect::<Vec<_>>();
        match join_all(keys.iter().map(|key| self.revoke_key(&key.id))).await.into_iter().collect::<Result<(), _>>() {
            Ok(()) => Ok(keys),
            Err(error) if keys.len() > 1 => Err(error.unconfirmed()),
            Err(error) => Err(error),
        }
    }
}
