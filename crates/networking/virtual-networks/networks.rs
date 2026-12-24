use core::future::ready;
use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Discovery, Identity, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Recorded, Refusal, Scope, Submission};

use crate::resources::{IngressRule, Network, NextHop, Resource};
use crate::topology::{NatSpec, NetworkSpec, Source};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "google")]
pub mod google;

// --- [VALUES] --------------------------------------------------------------------------

#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
const NAME: &str = "network";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    HoldsTables,
    RoutesNat,
    RoutesPeerings,
    Serial,
    SubnetsHoldRanges,
    TagsMembers,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub identity: Identity,
    pub zone: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Request<'request> {
    pub owner: Uuid,
    pub source: &'request Source,
    pub network: Option<&'request Observation<Resource>>,
    pub desired: Desired<'request>,
    pub(crate) is_known: bool,
}

impl Request<'_> {
    #[must_use]
    pub fn lookup(&self) -> Lookup<'_> {
        match self.source {
            Source::Create => Lookup::Owner(self.owner),
            Source::Read(id) | Source::Adopt(id) => Lookup::Id(id),
        }
    }

    #[must_use]
    pub fn network_id(&self) -> &str { self.network.map_or_default(|network| network.identity.id.as_str()) }
}

#[derive(Debug, Clone)]
pub enum Desired<'request> {
    Network(&'request NetworkSpec),
    Subnet { prefix: IpNet, location: Option<&'request str> },
    Firewall { subnets: BTreeMap<IpNet, &'request str> },
    Ingress { firewall: &'request str, rule: IngressRule },
    NatGateway { subnet: &'request str, spec: &'request NatSpec },
    Peering { remote: &'request str, network: &'request Network, accepts: bool },
    IpForwarding { subnet: &'request str, machine: &'request Machine },
    RouteTable { subnet: &'request str, routes: BTreeMap<IpNet, Option<NextHop>>, members: Vec<&'request Machine> },
}

// --- [PROVIDERS]

#[async_trait]
pub trait NetworkProvider: Scope {
    fn has(&self, capability: Capability) -> bool;

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError>;

    fn discover(&self) -> Discovery<'_, Resource>;

    async fn read(&self, request: &Request<'_>) -> Result<Option<Observation<Resource>>, ProviderError>;

    async fn put(&self, request: &Request<'_>, found: Option<&Observation<Resource>>, id: Uuid) -> Result<Submission, ProviderError>;

    fn marks(&self, _: &Resource) -> bool { false }

    async fn mark(&self, found: &Observation<Resource>, _: Uuid, _: Uuid) -> Result<Submission, ProviderError> {
        Err(self.provider().refuse(&found.identity.id, Refusal::Unsupported("the provider records no owner on it")))
    }

    async fn delete(&self, found: &Observation<Resource>, id: Uuid) -> Result<Submission, ProviderError>;
}

#[derive(Debug, Clone)]
pub struct Networks(pub(crate) Arc<dyn NetworkProvider>);

impl<P> From<P> for Networks
where P: NetworkProvider + 'static
{
    fn from(provider: P) -> Self { Self(Arc::new(provider)) }
}

impl Networks {
    #[must_use]
    pub fn provider(&self) -> Provider { self.0.provider() }

    pub fn discover(&self) -> Discovery<'_, Resource> { self.0.discover() }

    pub async fn read(&self, identity: &Identity) -> Result<Option<Observation<Resource>>, ProviderError> {
        self.discover().try_filter(|found| ready(found.is(self.provider(), identity))).try_next().await
    }

    pub async fn adopt(&self, held: &Recorded, request: Uuid) -> Result<Submission, ProviderError> {
        let (id, owner) = (&held.identity.id, self.owner(held)?);
        match self.read(&held.identity).await?.ok_or_else(|| self.provider().refuse(id, Refusal::Absent))? {
            found if found.is_owned_by(owner) => Ok(Submission::new(id, None)),
            found if found.owner.is_none() && self.0.marks(&found.observed) => self.0.mark(&found, owner, request).await,
            found if found.owner.is_none() => Ok(Submission::new(id, None)),
            _ => Err(self.provider().refuse(id, Refusal::Foreign)),
        }
    }

    pub async fn delete(&self, held: &Recorded, request: Uuid) -> Result<Submission, ProviderError> {
        let owner = self.owner(held)?;
        match self.read(&held.identity).await? {
            Some(found) if found.is_owned_by(owner) || found.owner.is_none() && !self.0.marks(&found.observed) => self.0.delete(&found, request).await,
            Some(_) => Err(self.provider().refuse(&held.identity.id, Refusal::Foreign)),
            None => Ok(Submission { id: None, operation: None }),
        }
    }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.0.status(operation).await }

    pub(crate) fn held(&self, owner: Uuid, source: &Source, found: Observation<Resource>) -> Observation<Resource> {
        let is_granted = matches!(source, Source::Adopt(_)) || matches!(found.observed, Resource::IpForwarding(_));
        let is_unmarked = found.owner.is_none() && is_granted && !self.0.marks(&found.observed);
        let owner = if is_unmarked { Some(Owner::Request(owner)) } else { found.owner };
        Observation { owner, ..found }
    }

    fn owner(&self, held: &Recorded) -> Result<Uuid, ProviderError> { held.owner.ok_or_else(|| self.provider().refuse(&held.identity.id, "changing it needs its recorded owner")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
fn listed<T>(found: Result<impl IntoIterator<Item = T>, ProviderError>, describe: impl Fn(T) -> Result<Observation<Resource>, ProviderError>) -> Vec<Result<Observation<Resource>, ProviderError>> {
    found.map_or_else(|error| vec![Err(error)], |found| found.into_iter().map(describe).collect())
}

#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
fn named_owner(name: &str) -> Option<Owner> { name.strip_prefix(NAME)?.strip_prefix('-')?.parse().ok().map(Owner::Request) }

#[cfg(any(feature = "azure", feature = "google"))]
fn rule_name(owner: Uuid, rule: impl core::fmt::Display) -> String { Lookup::Owner(Uuid::new_v5(&owner, rule.to_string().as_bytes())).name(NAME).into_owned() }
