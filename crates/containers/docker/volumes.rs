use bollard::errors::Error;
use bollard::models::{Volume, VolumeCreateRequest};
use bollard::query_parameters::{ListContainersOptions, RemoveVolumeOptions};
use nonempty_collections::NEVec;

use crate::client::Docker;
use crate::containers::summary_id;
use crate::errors::{Conflict, ConflictOwner, DockerError, found};
use crate::projects::{Label, Project, filters};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn volume(&self, name: &str) -> Result<Option<Volume>, DockerError> { found(self.api().inspect_volume(name).await) }

    pub async fn ensure_volume(&self, project: &Project, request: VolumeCreateRequest) -> Result<Volume, DockerError> {
        let name = request.name.as_deref().filter(|name| !name.is_empty()).ok_or_else(|| DockerError::missing("volume name"))?;
        let observed = match self.volume(name).await? {
            Some(volume) => volume,
            None => match self.api().create_volume(request.clone()).await {
                Ok(volume) => volume,
                Err(source) => match self.volume(name).await {
                    Ok(Some(volume)) => volume,
                    _ => return Err(source.into()),
                },
            },
        };
        let matches = observed.name == name
            && project.namespace.admits(request.labels.as_ref(), Some(&observed.labels))
            && request.labels.iter().flatten().all(|(key, value)| observed.labels.get(key) == Some(value))
            && request.driver.as_deref().filter(|driver| !driver.is_empty()).is_none_or(|driver| observed.driver == driver)
            && request.driver_opts.iter().flatten().all(|(key, value)| observed.options.get(key) == Some(value));
        matches.ok_or_else(|| Conflict { name: name.to_owned(), owner: ConflictOwner::Volume })?;
        Ok(observed)
    }

    pub async fn remove_owned_volume(&self, project: &Project, name: &str) -> Result<(), DockerError> {
        match self.volume(name).await? {
            None => Ok(()),
            Some(held) if held.name == name && project.owns(Some(&held.labels)) && project.label(Some(&held.labels), Label::Session).is_none() => {
                self.require_unused(name).await?;
                match found(self.api().remove_volume(name, None::<RemoveVolumeOptions>).await) {
                    Err(source @ DockerError::Engine(Error::DockerResponseServerError { status_code: 409, .. })) => self.require_unused(name).await.and(Err(source)),
                    removed => removed.map(drop),
                }?;
                self.volume(name).await?.is_none().ok_or_else(|| DockerError::NotRemoved { subject: name.to_owned() })
            }
            Some(_) => Err(Conflict { name: name.to_owned(), owner: ConflictOwner::Volume }.into()),
        }
    }

    async fn require_unused(&self, name: &str) -> Result<(), DockerError> {
        let options = ListContainersOptions { all: true, filters: Some(filters("volume", vec![name.to_owned()])), ..ListContainersOptions::default() };
        let users = self.api().list_containers(Some(options)).await?;
        let users = users.iter().map(|held| summary_id(held).map(|id| Conflict { name: name.to_owned(), owner: ConflictOwner::VolumeUser(id.to_owned()) })).collect::<Result<_, _>>()?;
        NEVec::try_from_vec(users).map_or(Ok(()), |users| Err(DockerError::Conflict(users)))
    }
}
