use core::future::ready;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Discovery, Identity, Lookup, Observation, Operation, Owner, Progress, ProviderError, Refusal, Scope, Submission};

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

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
const UNSUPPORTED: Refusal = Refusal::Unsupported("the provider has no change for it");

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    HoldsNat,
    HoldsTables,
    RoutesPeerings,
    Serial,
    SetsForwarding,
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
pub trait Networks: Scope {
    fn has(&self, capability: Capability) -> bool;

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError>;

    fn list(&self) -> Discovery<'_, Resource>;

    async fn read(&self, request: &Request<'_>) -> Result<Option<Observation<Resource>>, ProviderError>;

    async fn put(&self, request: &Request<'_>, found: Option<&Observation<Resource>>, id: Uuid) -> Result<Submission, ProviderError>;

    fn marks(&self, _: &Resource) -> bool { false }

    async fn mark(&self, found: &Observation<Resource>, _: Uuid, _: Uuid) -> Result<Submission, ProviderError> {
        Err(self.provider().refuse(&found.identity.id, Refusal::Unsupported("the provider records no owner on it")))
    }

    async fn delete(&self, found: &Observation<Resource>, id: Uuid) -> Result<Submission, ProviderError>;

    async fn progress(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.status(operation).await }
}

impl dyn Networks + '_ {
    pub fn discover(&self) -> Discovery<'_, Resource> { self.list().try_filter(|found| ready(self.location().contains(self.provider(), &found.location))).boxed() }

    pub async fn adopt(&self, found: &Observation<Resource>, owner: Uuid, request: Uuid) -> Result<Submission, ProviderError> {
        match &found.owner {
            None if self.marks(&found.observed) => self.mark(found, owner, request).await,
            Some(held) if *held != Owner::Request(owner) => Err(self.provider().refuse(&found.identity.id, Refusal::Foreign)),
            None | Some(_) => Ok(Submission::new(&found.identity.id, None)),
        }
    }

    pub async fn remove(&self, found: &Observation<Resource>, owner: Uuid, request: Uuid) -> Result<Submission, ProviderError> {
        let is_own = found.is_owned_by(owner) || found.owner.is_none() && !self.marks(&found.observed);
        is_own.ok_or_else(|| self.provider().refuse(&found.identity.id, Refusal::Foreign))?;
        self.delete(found, request).await
    }

    pub(crate) fn held(&self, owner: Uuid, source: &Source, found: Observation<Resource>) -> Observation<Resource> {
        let is_granted = matches!(source, Source::Adopt(_)) || matches!(found.observed, Resource::IpForwarding(_));
        let is_unmarked = found.owner.is_none() && is_granted && !self.marks(&found.observed);
        let owner = if is_unmarked { Some(Owner::Request(owner)) } else { found.owner };
        Observation { owner, ..found }
    }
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

#[cfg(any(feature = "azure", feature = "google"))]
fn named_rules(owner: Option<Uuid>, name: Option<&str>, decoded: Result<Vec<IngressRule>, String>) -> Vec<(bool, Result<IngressRule, String>)> {
    let is_own = |rule: &IngressRule| owner.is_some_and(|owner| name == Some(&rule_name(owner, rule)));
    decoded.map_or_else(|text| vec![(false, Err(text))], |rules| rules.into_iter().map(|rule| (is_own(&rule), Ok(rule))).collect())
}
