use uuid::Uuid;
use zirbana_accounts::{Progress, ProviderError};

use crate::machines::MachineIdentity;
use crate::resource::{Found, Lookup, Operation, Submitted, providers};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "incus")]
pub mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

providers! {
    #[derive(Debug, Clone)]
    Images as images {
        "aws" Aws(aws::Images),
        "azure" Azure(azure::Images),
        "digitalocean" Digitalocean(digitalocean::Images),
        "google" Google(google::Images),
        "incus" Incus(incus::Images),
    }
}

impl Images {
    pub async fn read(&self, lookup: Lookup<'_>, machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> { images!(self, images => images.read(lookup, machine).await) }

    pub async fn create(&self, machine: MachineIdentity<'_>, owner: Uuid) -> Result<Submitted, ProviderError> { images!(self, images => images.create(machine, owner).await) }

    pub async fn delete(&self, image: &Found<()>, request: Uuid) -> Result<Submitted, ProviderError> {
        let owner = image.owner.ok_or_else(|| ProviderError::configuration(self.provider(), &image.identity.id, "deleting an image requires its recorded owner"))?;
        match self.read(Lookup::Id(&image.identity.id), None).await? {
            None => Ok(Submitted::unchanged(&image.identity.id)),
            Some(current) if current.is_unchanged(self.provider(), image) => images!(self, images => images.delete(&current.identity, owner, request).await),
            Some(_) => Err(ProviderError::configuration(self.provider(), &image.identity.id, "the image's identity or owner changed")),
        }
    }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { images!(self, images => images.status(operation.try_into()?).await) }
}
