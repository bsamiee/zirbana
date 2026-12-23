use core::net::IpAddr;
use std::sync::Arc;

use async_trait::async_trait;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use crate::disks::Attachment;
use crate::machines::{Instance, MachineIdentity};
use crate::resource::{Identity, Lookup, Observation, Scope, Submission, claimable, holder, is_same, recorded};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBSERVED]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    pub ip: Option<IpAddr>,
    pub assigned: Vec<Attachment>,
    pub release_supported: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressFamily {
    Ipv4,
    Ipv6,
}

// --- [PROVIDERS]

#[async_trait(?Send)]
pub trait AddressProvider: Scope {
    fn marks_owners(&self) -> bool { true }

    fn supports_adoption(&self) -> bool { false }

    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Address>>, ProviderError>;

    async fn create(&self, family: AddressFamily, machine: Option<&Observation<Instance>>, owner: Uuid) -> Result<Submission, ProviderError>;

    async fn adopt(&self, address: &Observation<Address>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        Err(ProviderError::configuration(self.provider(), &address.identity.id, "the provider does not mark an independent address"))
    }

    fn interface<'machine>(&self, machine: &'machine Observation<Instance>, requested: Option<&'machine str>) -> Result<Option<&'machine str>, ProviderError> {
        interface(self.provider(), machine, requested)
    }

    fn matches_interface(&self, expected: &str, held: &str) -> bool { is_same(self.provider(), expected, held) }

    async fn assign(&self, address: &Observation<Address>, machine: &Observation<Instance>, interface: Option<&str>, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn unassign(&self, address: &Observation<Address>, machine: &Observation<Instance>, held: &Attachment, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn delete(&self, address: &Observation<Address>, request: Uuid) -> Result<Option<Operation>, ProviderError>;
}

#[derive(Debug, Clone)]
pub struct Addresses(Arc<dyn AddressProvider>);

impl<P> From<P> for Addresses
where P: AddressProvider + 'static
{
    fn from(provider: P) -> Self { Self(Arc::new(provider)) }
}

impl Addresses {
    #[must_use]
    pub fn provider(&self) -> Provider { self.0.provider() }

    #[must_use]
    pub fn marks_owners(&self) -> bool { self.0.marks_owners() }

    #[must_use]
    pub fn supports_adoption(&self) -> bool { self.0.supports_adoption() }

    #[must_use]
    pub fn matches_interface(&self, expected: &str, held: &str) -> bool { self.0.matches_interface(expected, held) }

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Address>>, ProviderError> { self.0.read(lookup).await }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.0.status(operation).await }

    pub async fn create(&self, family: AddressFamily, machine: Option<MachineIdentity<'_>>, owner: Uuid) -> Result<Submission, ProviderError> {
        let machine = match machine {
            Some(machine) => Some(holder(&*self.0, machine).await?),
            None => None,
        };
        self.0.create(family, machine.as_ref(), owner).await
    }

    pub async fn adopt(&self, address: &Identity, owner: Uuid) -> Result<Submission, ProviderError> {
        let found = self.read(Lookup::Id(&address.id)).await?;
        let operation = match claimable(self.provider(), found, (&address.id, &address.immutable), owner)? {
            Some(found) => self.0.adopt(&found, owner).await?,
            None => None,
        };
        Ok(Submission::new(&address.id, operation))
    }

    pub async fn assign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, owner: Option<Uuid>, request: Uuid) -> Result<Submission, ProviderError> {
        let (found, target) = futures::join!(self.identified(address, owner), holder(&*self.0, machine));
        let (found, target) = (found?, target?);
        let interface = self.0.interface(&target, interface)?;
        let operation = match found.observed.assigned.as_slice() {
            [] => self.0.assign(&found, &target, interface, request).await?,
            [held] if self.at(held, machine.id, interface) => None,
            _ => return Err(ProviderError::configuration(self.provider(), &address.id, "the address is assigned elsewhere")),
        };
        Ok(Submission::new(&address.id, operation))
    }

    pub async fn unassign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, owner: Option<Uuid>, request: Uuid) -> Result<Submission, ProviderError> {
        let found = self.identified(address, owner).await?;
        let operation = match found.observed.assigned.as_slice() {
            [] => None,
            [held] if self.at(held, machine.id, interface) => self.0.unassign(&found, &holder(&*self.0, machine).await?, held, request).await?,
            _ => return Err(ProviderError::configuration(self.provider(), &address.id, "the address is assigned elsewhere")),
        };
        Ok(Submission::new(&address.id, operation))
    }

    pub async fn delete(&self, address: &Observation<Address>, request: Uuid) -> Result<Submission, ProviderError> {
        let Identity { id, immutable } = &address.identity;
        (!self.0.marks_owners() || address.owner.is_some()).ok_or_else(|| ProviderError::configuration(self.provider(), id, "deleting it requires its recorded owner"))?;
        let operation = match self.read(Lookup::Id(id)).await? {
            Some(found) => {
                let found = recorded(self.provider(), Some(found), (id, immutable), address.owner)?;
                found.observed.release_supported.ok_or_else(|| ProviderError::configuration(self.provider(), id, "the provider cannot release this reservation by its recorded identity"))?;
                found.observed.assigned.is_empty().ok_or_else(|| ProviderError::configuration(self.provider(), id, "the address is still assigned"))?;
                self.0.delete(&found, request).await?
            }
            None => None,
        };
        Ok(Submission::new(id, operation))
    }

    async fn identified(&self, address: &Identity, owner: Option<Uuid>) -> Result<Observation<Address>, ProviderError> {
        recorded(self.provider(), self.read(Lookup::Id(&address.id)).await?, (&address.id, &address.immutable), owner)
    }

    fn at(&self, held: &Attachment, machine: &str, interface: Option<&str>) -> bool {
        is_same(self.provider(), &held.machine, machine) && interface.is_none_or(|expected| held.interface.as_deref().is_some_and(|held| self.0.matches_interface(expected, held)))
    }
}

fn interface<'machine>(provider: Provider, machine: &'machine Observation<Instance>, requested: Option<&str>) -> Result<Option<&'machine str>, ProviderError> {
    let interfaces = &machine.observed.interfaces;
    let selected = match requested {
        Some(requested) => interfaces.iter().find(|held| is_same(provider, &held.id, requested)),
        None => interfaces.iter().filter(|held| held.primary || interfaces.len() == 1).exactly_one().ok(),
    };
    (selected.is_some() || requested.is_none() && interfaces.is_empty())
        .then(|| selected.map(|held| held.id.as_str()))
        .ok_or_else(|| ProviderError::configuration(provider, &machine.identity.id, "select one of the machine's network interfaces"))
}
