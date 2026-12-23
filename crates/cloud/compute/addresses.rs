use core::net::IpAddr;
use std::sync::Arc;

use async_trait::async_trait;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use crate::disks::Attachment;
use crate::machines::{Instance, MachineIdentity};
use crate::resource::{Identity, Lookup, Observation, Scope, Submission, holder, is_same, recorded, removable};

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

    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Address>>, ProviderError>;

    async fn create(&self, family: AddressFamily, machine: Option<&Observation<Instance>>, owner: Uuid) -> Result<Submission, ProviderError>;

    async fn assign(&self, address: &Observation<Address>, machine: &Observation<Instance>, interface: Option<&str>, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn unassign(&self, address: &Observation<Address>, held: &Attachment, request: Uuid) -> Result<Option<Operation>, ProviderError>;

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

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Address>>, ProviderError> { self.0.read(lookup).await }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.0.status(operation).await }

    pub async fn create(&self, family: AddressFamily, machine: Option<MachineIdentity<'_>>, owner: Uuid) -> Result<Submission, ProviderError> {
        let machine = match machine {
            Some(machine) => Some(holder(&*self.0, machine).await?),
            None => None,
        };
        self.0.create(family, machine.as_ref(), owner).await
    }

    pub async fn assign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, request: Uuid) -> Result<Submission, ProviderError> {
        let (found, target) = futures::join!(self.identified(address), holder(&*self.0, machine));
        let (found, target) = (found?, target?);
        let interface = self.interface(&target, interface)?;
        let operation = match found.observed.assigned.as_slice() {
            [] => self.0.assign(&found, &target, interface, request).await?,
            [held] if is_same(self.provider(), &held.machine, machine.id) && interface.zip(held.interface.as_deref()).is_none_or(|(wanted, held)| is_same(self.provider(), wanted, held)) => None,
            _ => return Err(ProviderError::configuration(self.provider(), &address.id, "the address is assigned elsewhere")),
        };
        Ok(Submission::new(&address.id, operation))
    }

    pub async fn unassign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, request: Uuid) -> Result<Submission, ProviderError> {
        let (found, source) = futures::join!(self.identified(address), holder(&*self.0, machine));
        let found = found?;
        source?;
        let operation = match found.observed.assigned.as_slice() {
            [] => None,
            [held]
                if is_same(self.provider(), &held.machine, machine.id) && interface.is_none_or(|expected| held.interface.as_deref().is_some_and(|held| is_same(self.provider(), expected, held))) =>
                self.0.unassign(&found, held, request).await?,
            _ => return Err(ProviderError::configuration(self.provider(), &address.id, "the address is assigned elsewhere")),
        };
        Ok(Submission::new(&address.id, operation))
    }

    pub async fn delete(&self, address: &Observation<Address>, request: Uuid) -> Result<Submission, ProviderError> {
        let id = &address.identity.id;
        let current = self.read(Lookup::Id(id)).await?.map(|found| Observation { owner: found.owner.or_else(|| address.owner.filter(|_| !self.0.marks_owners())), ..found });
        let operation = match removable(self.provider(), current, address)? {
            None => None,
            Some(found) if found.observed.assigned.is_empty() => self.0.delete(&found, request).await?,
            Some(_) => return Err(ProviderError::configuration(self.provider(), id, "the address is still assigned")),
        };
        Ok(Submission::new(id, operation))
    }

    async fn identified(&self, address: &Identity) -> Result<Observation<Address>, ProviderError> {
        let found = self.read(Lookup::Id(&address.id)).await?;
        let owner = found.as_ref().and_then(|found| found.owner);
        recorded(self.provider(), found, MachineIdentity { id: &address.id, immutable: &address.immutable, owner })
    }

    fn interface<'found>(&self, machine: &'found Observation<Instance>, requested: Option<&str>) -> Result<Option<&'found str>, ProviderError> {
        let interfaces = &machine.observed.interfaces;
        let selected = match requested {
            Some(requested) => interfaces.iter().find(|held| is_same(self.provider(), &held.id, requested)),
            None => interfaces.iter().filter(|held| held.primary || interfaces.len() == 1).exactly_one().ok(),
        };
        (selected.is_some() || requested.is_none() && interfaces.is_empty())
            .then(|| selected.map(|held| held.id.as_str()))
            .ok_or_else(|| ProviderError::configuration(self.provider(), &machine.identity.id, "select one of the machine's network interfaces"))
    }
}
