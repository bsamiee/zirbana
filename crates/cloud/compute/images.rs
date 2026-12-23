use uuid::Uuid;
use zirbana_accounts::{Progress, Provider, ProviderError};

use crate::machines::MachineIdentity;
use crate::resource::{Found, Lookup, Operation, Submitted};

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

macro_rules! dispatch {
    ($images:expr, $provider:ident => $operation:expr) => {
        match $images {
            #[cfg(feature = "aws")]
            Images::Aws($provider) => $operation,
            #[cfg(feature = "azure")]
            Images::Azure($provider) => $operation,
            #[cfg(feature = "digitalocean")]
            Images::Digitalocean($provider) => $operation,
            #[cfg(feature = "google")]
            Images::Google($provider) => $operation,
            #[cfg(feature = "incus")]
            Images::Incus($provider) => $operation,
        }
    };
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Images {
    #[cfg(feature = "aws")]
    Aws(aws::Images),
    #[cfg(feature = "azure")]
    Azure(azure::Images),
    #[cfg(feature = "digitalocean")]
    Digitalocean(digitalocean::Images),
    #[cfg(feature = "google")]
    Google(google::Images),
    #[cfg(feature = "incus")]
    Incus(incus::Images),
}

impl Images {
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
            #[cfg(feature = "incus")]
            Self::Incus(_) => Provider::Incus,
        }
    }

    pub async fn read(&self, lookup: Lookup<'_>, machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> { dispatch!(self, images => images.read(lookup, machine).await) }

    pub async fn create(&self, machine: MachineIdentity<'_>, owner: Uuid) -> Result<Submitted, ProviderError> { dispatch!(self, images => images.create(machine, owner).await) }

    pub async fn delete(&self, image: &Found<()>, request: Uuid) -> Result<Submitted, ProviderError> {
        let owner = image.owner.ok_or_else(|| ProviderError::configuration(self.provider(), &image.identity.id, "deleting an image requires its recorded owner"))?;
        match self.read(Lookup::Id(&image.identity.id), None).await? {
            None => Ok(Submitted::new(&image.identity.id, None)),
            Some(current) if current.is_unchanged(self.provider(), image) => dispatch!(self, images => images.delete(&current.identity, owner, request).await),
            Some(_) => Err(ProviderError::configuration(self.provider(), &image.identity.id, "the image's identity or owner changed")),
        }
    }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { dispatch!(self, images => images.status(operation.try_into()?).await) }
}
