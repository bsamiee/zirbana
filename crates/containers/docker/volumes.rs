use std::collections::HashMap;

use bollard::models::{Volume, VolumeCreateRequest};
use bollard::query_parameters::{ListVolumesOptions, RemoveVolumeOptions};
use itertools::Itertools;

use crate::client::Docker;
use crate::errors::{Conflict, ConflictOwner, DockerError, found};
use crate::projects::{Namespace, warn};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Inventory {
    pub(crate) volumes: Vec<Volume>,
    pub(crate) is_complete: bool,
}

impl Inventory {
    pub(crate) fn joined(self, other: Self) -> Self {
        let volumes = self.volumes.into_iter().chain(other.volumes).unique_by(|volume| volume.name.clone()).collect();
        Self { volumes, is_complete: self.is_complete && other.is_complete }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn volume(&self, name: &str) -> Result<Option<Volume>, DockerError> { found(self.api().inspect_volume(name).await) }

    pub async fn ensure_volume(&self, namespace: &Namespace, request: VolumeCreateRequest) -> Result<Volume, DockerError> {
        let name = request.name.as_deref().filter(|name| !name.is_empty()).ok_or_else(|| DockerError::missing("volume name"))?;
        let observed = match self.api().create_volume(request.clone()).await {
            Ok(held) => held,
            Err(refused) => self.volume(name).await.ok().flatten().ok_or_else(|| DockerError::from(refused))?,
        };
        let matches = observed.name == name
            && request.driver.as_deref().filter(|driver| !driver.is_empty()).is_none_or(|driver| observed.driver == driver)
            && request.driver_opts.iter().flatten().all(|(key, value)| observed.options.get(key) == Some(value));
        let owner = namespace.conflict(request.labels.as_ref(), Some(&observed.labels), ConflictOwner::Volume).or_else(|| (!matches).then_some(ConflictOwner::Volume));
        owner.map_or(Ok(observed), |owner| Err(Conflict { name: name.to_owned(), owner }.into()))
    }

    pub async fn remove_volume(&self, name: &str) -> Result<(), DockerError> { found(self.api().remove_volume(name, None::<RemoveVolumeOptions>).await).map(drop) }

    pub(crate) async fn volumes(&self, filters: HashMap<String, Vec<String>>) -> Result<Vec<Volume>, DockerError> { Ok(self.volume_inventory(filters).await?.volumes) }

    pub(crate) async fn volume_inventory(&self, filters: HashMap<String, Vec<String>>) -> Result<Inventory, DockerError> {
        let listed = self.api().list_volumes(Some(ListVolumesOptions { filters: Some(filters) })).await?;
        let warnings = listed.warnings.unwrap_or_default();
        let is_complete = warnings.iter().all(String::is_empty);
        warn("volumes", warnings);
        Ok(Inventory { volumes: listed.volumes.unwrap_or_default(), is_complete })
    }
}
