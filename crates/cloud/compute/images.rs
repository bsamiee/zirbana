use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use crate::machines::{Instance, MachineIdentity};
use crate::resource::{Found, Lookup, Scope, Submitted, holder, removable};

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

#[async_trait(?Send)]
pub trait ImageProvider: Scope {
    async fn read(&self, lookup: Lookup<'_>, machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError>;

    async fn create(&self, machine: &Found<Instance>, owner: Uuid) -> Result<Submitted, ProviderError>;

    async fn delete(&self, image: &Found<()>, request: Uuid) -> Result<Option<Operation>, ProviderError>;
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

    pub async fn read(&self, lookup: Lookup<'_>, machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> { self.0.read(lookup, machine).await }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.0.status(operation).await }

    pub async fn create(&self, machine: MachineIdentity<'_>, owner: Uuid) -> Result<Submitted, ProviderError> { self.0.create(&holder(&*self.0, machine).await?, owner).await }

    pub async fn delete(&self, image: &Found<()>, request: Uuid) -> Result<Submitted, ProviderError> {
        let id = &image.identity.id;
        let operation = match removable(self.provider(), self.read(Lookup::Id(id), None).await?, image)? {
            Some(found) => self.0.delete(&found, request).await?,
            None => None,
        };
        Ok(Submitted::new(id, operation))
    }
}
