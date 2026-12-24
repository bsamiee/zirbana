use bollard::models::{Volume, VolumeCreateRequest};

use crate::client::Docker;
use crate::errors::{Conflict, ConflictOwner, DockerError, found};
use crate::projects::{Namespace, ensured};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn volume(&self, name: &str) -> Result<Option<Volume>, DockerError> { found(self.api().inspect_volume(name).await) }

    pub async fn ensure_volume(&self, namespace: &Namespace, request: VolumeCreateRequest) -> Result<Volume, DockerError> {
        let name = request.name.as_deref().filter(|name| !name.is_empty()).ok_or_else(|| DockerError::missing("volume name"))?;
        let observed = ensured(async || self.volume(name).await, async || Ok(self.api().create_volume(request.clone()).await?)).await?;
        let matches = observed.name == name
            && namespace.admits(request.labels.as_ref(), Some(&observed.labels))
            && request.driver.as_deref().filter(|driver| !driver.is_empty()).is_none_or(|driver| observed.driver == driver)
            && request.driver_opts.iter().flatten().all(|(key, value)| observed.options.get(key) == Some(value));
        matches.ok_or_else(|| Conflict { name: name.to_owned(), owner: ConflictOwner::Volume })?;
        Ok(observed)
    }
}
