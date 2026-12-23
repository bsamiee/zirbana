use core::net::IpAddr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Progress, ProviderError};

use crate::disks::Attachment;
use crate::machines::MachineIdentity;
use crate::resource::{Found, Identity, Lookup, Operation, Submitted, providers};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub(crate) mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "digitalocean")]
pub(crate) mod digitalocean;
#[cfg(feature = "google")]
pub(crate) mod google;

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

providers! {
    #[derive(Debug, Clone)]
    Addresses as addresses {
        "aws" Aws(crate::machines::aws::Region),
        "azure" Azure(crate::machines::azure::ResourceGroup),
        "digitalocean" Digitalocean(crate::machines::digitalocean::Region),
        "google" Google(crate::machines::google::Zone),
    }
}

impl Addresses {
    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Address>>, ProviderError> { addresses!(self, addresses => addresses.read_address(lookup).await) }

    pub async fn create(&self, family: AddressFamily, machine: Option<MachineIdentity<'_>>, owner: Uuid) -> Result<Submitted, ProviderError> {
        addresses!(self, addresses => addresses.create_address(family, machine, owner).await)
    }

    pub async fn assign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, request: Uuid) -> Result<Submitted, ProviderError> {
        addresses!(self, addresses => addresses.assign_address(address, machine, interface, request).await)
    }

    pub async fn unassign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, request: Uuid) -> Result<Submitted, ProviderError> {
        addresses!(self, addresses => addresses.unassign_address(address, machine, interface, request).await)
    }

    pub async fn delete(&self, address: &Found<Address>, request: Uuid) -> Result<Submitted, ProviderError> {
        let owner = address.owner.ok_or_else(|| ProviderError::configuration(self.provider(), &address.identity.id, "releasing an address requires its recorded owner"))?;
        let unmarked = self.provider() == zirbana_accounts::Provider::Digitalocean;
        match self.read(Lookup::Id(&address.identity.id)).await?.map(|current| Found { owner: current.owner.or_else(|| unmarked.then_some(owner)), ..current }) {
            None => Ok(Submitted::unchanged(&address.identity.id)),
            Some(current) if current.is_unchanged(self.provider(), address) && current.observed.assigned.is_empty() =>
                addresses!(self, addresses => addresses.delete_address(&current.identity, owner, request).await),
            Some(_) => Err(ProviderError::configuration(self.provider(), &address.identity.id, "the address's identity, owner or assignment changed")),
        }
    }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { addresses!(self, addresses => addresses.status(operation.try_into()?).await) }
}
