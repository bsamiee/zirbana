use std::collections::BTreeSet;

use bollard::models::{Volume, VolumeCreateRequest};
use bollard::query_parameters::{ListContainersOptions, RemoveVolumeOptions};
use nonempty_collections::nev;

use crate::endpoint::Docker;
use crate::error::{DockerError, Held, Holder};
use crate::project::{Label, Project, belongs, labelled};
use crate::rollout::{filters, gone, identified};

impl Docker {
    pub async fn ensure_volume(&self, request: VolumeCreateRequest) -> Result<Volume, DockerError> {
        let name = request.name.as_deref().filter(|name| !name.is_empty()).ok_or_else(|| DockerError::Unanswered { subject: "volume name".to_owned() })?;
        let observed = match gone(self.inspect_volume(name).await)? {
            Some(volume) => volume,
            None => self.create_volume(request.clone()).await?,
        };
        let matches = observed.name == name
            && request.labels.iter().flatten().all(|(key, value)| observed.labels.get(key) == Some(value))
            && request.driver.as_ref().is_none_or(|driver| &observed.driver == driver)
            && request.driver_opts.iter().flatten().all(|(key, value)| observed.options.get(key) == Some(value));
        matches.then_some(observed).ok_or_else(|| DockerError::Held(nev![Held { name: name.to_owned(), holder: Holder::Volume }]))
    }

    pub async fn retire_volume(&self, project: &Project, name: &str) -> Result<(), DockerError> {
        match gone(self.inspect_volume(name).await)? {
            None => Ok(()),
            Some(held) if held.name == name && belongs(Some(&held.labels), project) && labelled(Some(&held.labels), Label::Session).is_none() => {
                let users = self.list_containers(Some(ListContainersOptions { all: true, filters: Some(filters("volume", vec![name.to_owned()])), ..ListContainersOptions::default() })).await?;
                let ids = users.iter().map(identified).collect::<Result<BTreeSet<_>, _>>()?;
                let holders = ids.into_iter().map(|id| Held { name: name.to_owned(), holder: Holder::VolumeAttachment(id.to_owned()) }).collect();
                nonempty_collections::NEVec::try_from_vec(holders).map_or(Ok(()), |conflicts| Err(DockerError::Held(conflicts)))?;
                gone(self.remove_volume(name, None::<RemoveVolumeOptions>).await)?;
                gone(self.inspect_volume(name).await)?.is_none().then_some(()).ok_or_else(|| DockerError::Present { subject: name.to_owned() })
            }
            Some(_) => Err(DockerError::Held(nev![Held { name: name.to_owned(), holder: Holder::Volume }])),
        }
    }
}
