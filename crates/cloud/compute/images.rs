use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use zirbana_accounts::{Lookup, Observation, Operation, Progress, Provider, ProviderError, Submission};

use crate::machines::{Instance, MachineIdentity};
use crate::resource::{Scope, holder, remove};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;
#[cfg(feature = "incus")]
pub mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait ImageProvider: Scope {
    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<()>>, ProviderError>;

    async fn create(&self, machine: &Observation<Instance>, owner: Uuid) -> Result<Submission, ProviderError>;

    async fn delete(&self, image: &Observation<()>, request: Uuid) -> Result<Option<Operation>, ProviderError>;
}

#[derive(Debug, Clone)]
pub struct Images(Arc<dyn ImageProvider>);

impl<P> From<P> for Images
where P: ImageProvider + 'static
{
    fn from(provider: P) -> Self { Self(Arc::new(provider)) }
}

impl Images {
    #[must_use]
    pub fn provider(&self) -> Provider { self.0.provider() }

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<()>>, ProviderError> { self.0.read(lookup).await }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.0.status(operation).await }

    pub async fn create(&self, machine: MachineIdentity<'_>, owner: Uuid) -> Result<Submission, ProviderError> { self.0.create(&holder(&*self.0, machine).await?, owner).await }

    pub async fn delete(&self, image: &Observation<()>, request: Uuid) -> Result<Submission, ProviderError> {
        let current = self.read(Lookup::Id(&image.identity.id)).await?;
        remove(image, self.provider(), current, async |found| self.0.delete(&found, request).await).await
    }
}
