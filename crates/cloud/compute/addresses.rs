use core::net::IpAddr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Progress, Provider, ProviderError};

use crate::disks::Attachment;
use crate::machines::MachineIdentity;
use crate::resource::{Found, Identity, Lookup, Operation, Submitted};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "google")]
pub mod google;

// --- [TYPES] ---------------------------------------------------------------------------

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

macro_rules! dispatch {
    ($addresses:expr, $provider:ident => $operation:expr) => {
        match $addresses {
            #[cfg(feature = "aws")]
            Addresses::Aws($provider) => $operation,
            #[cfg(feature = "azure")]
            Addresses::Azure($provider) => $operation,
            #[cfg(feature = "digitalocean")]
            Addresses::Digitalocean($provider) => $operation,
            #[cfg(feature = "google")]
            Addresses::Google($provider) => $operation,
        }
    };
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Addresses {
    #[cfg(feature = "aws")]
    Aws(aws::Addresses),
    #[cfg(feature = "azure")]
    Azure(azure::Addresses),
    #[cfg(feature = "digitalocean")]
    Digitalocean(digitalocean::Addresses),
    #[cfg(feature = "google")]
    Google(google::Addresses),
}

impl Addresses {
    #[must_use]
    pub const fn provider(&self) -> Provider {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(_) => Provider::Aws,
            #[cfg(feature = "azure")]
            Self::Azure(_) => Provider::Azure,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => Provider::Digitalocean,
            #[cfg(feature = "google")]
            Self::Google(_) => Provider::Google,
        }
    }

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Address>>, ProviderError> { dispatch!(self, addresses => addresses.read(lookup).await) }

    pub async fn create(&self, family: AddressFamily, owner: Uuid) -> Result<Submitted, ProviderError> { dispatch!(self, addresses => addresses.create(family, owner).await) }

    pub async fn assign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, request: Uuid) -> Result<Submitted, ProviderError> {
        dispatch!(self, addresses => addresses.assign(address, machine, interface, request).await)
    }

    pub async fn unassign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, request: Uuid) -> Result<Submitted, ProviderError> {
        dispatch!(self, addresses => addresses.unassign(address, machine, interface, request).await)
    }

    pub async fn delete(&self, address: &Found<Address>, request: Uuid) -> Result<Submitted, ProviderError> {
        let owner = address.owner.ok_or_else(|| ProviderError::configuration(self.provider(), &address.identity.id, "releasing an address requires its recorded owner"))?;
        match self.read(Lookup::Id(&address.identity.id)).await? {
            None => Ok(Submitted::new(&address.identity.id, None)),
            Some(current) if current.is_unchanged(self.provider(), address) && current.observed.assigned.is_empty() =>
                dispatch!(self, addresses => addresses.delete(&current.identity, owner, request).await),
            Some(_) => Err(ProviderError::configuration(self.provider(), &address.identity.id, "the address's identity, owner or assignment changed")),
        }
    }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { dispatch!(self, addresses => addresses.status(operation.try_into()?).await) }
}
