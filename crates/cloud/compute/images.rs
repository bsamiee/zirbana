use uuid::Uuid;
use zirbana_accounts::{Progress, ProviderError};

use crate::machines::MachineIdentity;
use crate::resource::{Found, Lookup, Operation, Submitted, providers};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub(crate) mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "digitalocean")]
pub(crate) mod digitalocean;
#[cfg(feature = "google")]
pub(crate) mod google;
#[cfg(feature = "incus")]
pub mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

providers! {
    #[derive(Debug, Clone)]
    Images as images {
        "aws" Aws(crate::machines::aws::Region),
        "azure" Azure(crate::machines::azure::ResourceGroup),
        "digitalocean" Digitalocean(crate::machines::digitalocean::Region),
        "google" Google(crate::machines::google::Zone),
        "incus" Incus(crate::machines::incus::Project),
    }
}

impl Images {
    pub async fn read(&self, lookup: Lookup<'_>, machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> { images!(self, images => images.read_image(lookup, machine).await) }

    pub async fn create(&self, machine: MachineIdentity<'_>, owner: Uuid) -> Result<Submitted, ProviderError> { images!(self, images => images.create_image(machine, owner).await) }

    pub async fn delete(&self, image: &Found<()>, request: Uuid) -> Result<Submitted, ProviderError> {
        let owner = image.owner.ok_or_else(|| ProviderError::configuration(self.provider(), &image.identity.id, "deleting an image requires its recorded owner"))?;
        match self.read(Lookup::Id(&image.identity.id), None).await? {
            None => Ok(Submitted::unchanged(&image.identity.id)),
            Some(current) if current.is_unchanged(self.provider(), image) => images!(self, images => images.delete_image(&current.identity, owner, request).await),
            Some(_) => Err(ProviderError::configuration(self.provider(), &image.identity.id, "the image's identity or owner changed")),
        }
    }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { images!(self, images => images.status(operation.try_into()?).await) }
}
