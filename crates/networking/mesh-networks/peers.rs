use core::{
    future::ready,
    net::IpAddr,
    ops::{ControlFlow, RangeInclusive},
    time::Duration,
};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::{TryFutureExt, TryStreamExt};
use ipnet::IpNet;
use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Comparison, Deadline, Difference, MutationBatch, Observation, Owner, Provider, ProviderError, Refusal, Resource, Supplier};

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
    pub fn after(&self, change: &BTreeMap<IpNet, bool>) -> Result<BTreeSet<IpNet>, Refusal> {
        let prefixes = change.iter().map(|(range, enabled)| (range.trunc(), *enabled)).collect::<BTreeMap<_, _>>();
        change.iter().all(|(range, enabled)| prefixes.get(&range.trunc()) == Some(enabled)).ok_or(Refusal::Invalid("one prefix cannot be enabled and withdrawn together"))?;
        let unchanged = self.enabled.iter().copied().filter(|range| !prefixes.contains_key(range));
        Ok(unchanged.chain(prefixes.iter().filter_map(|(&range, &enabled)| enabled.then_some(range))).collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Approval(bool),
    Routes(BTreeMap<IpNet, bool>),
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

impl Peer {
    #[must_use]
    pub fn observe(self, id: String, name: String, failure: Option<String>) -> Observation<Self> {
        let ready = self.connected == Some(true) && self.approved && !self.addresses.is_empty() && failure.is_none();
        Observation { name: Some(name), failure, ..Observation::new(id.clone(), id, None, ready, self) }
    }

    fn difference(&self, change: &Change) -> Result<Option<Difference>, Refusal> {
        match change {
            Change::Approval(approved) => Ok((*approved != self.approved).then(|| Difference::new("approved", approved, self.approved))),
            Change::Routes(edits) => {
                let routes = self.routes.as_ref().ok_or(Refusal::Unsupported("the control plane does not expose this peer's routes"))?;
                let desired = routes.after(edits)?;
                Ok((desired != routes.enabled).then(|| Difference::new("routes", desired, &routes.enabled)))
            }
        }
    }
}

impl Resource for Peer {
    type Change<'input> = Change;
    type Request<'input> = ();

    fn compare(peer: &Observation<Self>, change: &Change, _: Provider, (): ()) -> Comparison {
        match peer.observed.difference(change) {
            Ok(difference) => Comparison { differences: Vec::from_iter(difference), ..Comparison::default() },
            Err(refusal) => Comparison { refusal: Some(refusal), ..Comparison::default() },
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

    fn key_lifetimes(&self) -> RangeInclusive<Duration>;

    fn key_description(&self, _: &str) -> Result<(), Refusal> { Ok(()) }

    async fn issue_key(&self, spec: &EnrollmentKeySpec<'_>, description: &str) -> Result<IssuedKey, ProviderError>;

    async fn create_enrollment_key(&self, spec: &EnrollmentKeySpec<'_>) -> Result<IssuedKey, ProviderError> {
        let description = spec.name();
        self.key_description(&description).map_err(|reason| self.provider().refuse(&description, reason))?;
        self.key_lifetimes().contains(&spec.lifetime).ok_or_else(|| self.provider().refuse(&description, "the key lifetime is outside the provider's range"))?;
        let previous = self.delete_enrollment_keys(spec.request).await?;
        match self.issue_key(spec, &description).await {
            Err(error) if !previous.is_empty() => Err(error.unconfirmed()),
            result => result,
        }
    }

    async fn revoke_key(&self, id: &str) -> Result<(), ProviderError>;

    async fn delete_enrollment_keys(&self, request: Uuid) -> Result<Vec<EnrollmentKey>, ProviderError> {
        let suffix = Owner::name("", request);
        let keys = self.enrollment_keys().await?.into_iter().filter(|key| key.name.ends_with(&suffix)).collect::<Vec<_>>();
        MutationBatch::default().then(keys.iter().map(|key| self.revoke_key(&key.id).map_ok(|()| None))).await?;
        Ok(keys)
    }
}

impl dyn Peers + '_ {
    pub async fn peer_at(&self, address: IpAddr, within: Duration) -> Result<Observation<Peer>, ProviderError> {
        let supplier: &dyn Supplier<Peer> = self;
        let pending = || self.provider().refuse(address, Refusal::State("no peer reports this address"));
        let lookup = async || {
            let matches = supplier.discover().try_filter(|peer| ready(peer.observed.addresses.contains(&address))).try_collect::<Vec<_>>().await?;
            Ok(match self.provider().unique(address, matches)? {
                Some(peer) => ControlFlow::Break(peer),
                None => ControlFlow::Continue(pending().into()),
            })
        };
        Deadline::after(within).poll(lookup, |last| last.unwrap_or_else(pending)).await
    }
}
