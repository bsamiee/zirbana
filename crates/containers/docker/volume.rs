use std::collections::BTreeSet;

use bollard::errors::Error;
use bollard::models::{Volume, VolumeCreateRequest};
use bollard::query_parameters::{ListContainersOptions, RemoveVolumeOptions};
use nonempty_collections::{NEVec, nev};

use crate::endpoint::Docker;
use crate::errors::{DockerError, Held, Holder};
use crate::project::{Label, Project, belongs, labelled, owns_scope};
use crate::rollout::{filters, gone, identified};

impl Docker {
    pub async fn ensure_volume(&self, request: VolumeCreateRequest) -> Result<Volume, DockerError> {
        let name = request.name.as_deref().filter(|name| !name.is_empty()).ok_or_else(|| DockerError::Unanswered { subject: "volume name".to_owned() })?;
        let observed = match gone(self.inspect_volume(name).await)? {
            Some(volume) => volume,
            None => match self.create_volume(request.clone()).await {
                Ok(volume) => volume,
                Err(source) => match gone(self.inspect_volume(name).await) {
                    Ok(Some(volume)) => volume,
                    _ => return Err(source.into()),
                },
            },
        };
        let requested_labels = request.labels.as_ref();
        let matches = observed.name == name
            && (labelled(requested_labels, Label::Project).is_none() || owns_scope(requested_labels, Some(&observed.labels)))
            && requested_labels.into_iter().flatten().all(|(key, value)| observed.labels.get(key) == Some(value))
            && request.driver.as_deref().filter(|driver| !driver.is_empty()).is_none_or(|driver| observed.driver == driver)
            && request.driver_opts.iter().flatten().all(|(key, value)| observed.options.get(key) == Some(value));
        matches.then_some(observed).ok_or_else(|| DockerError::Held(nev![Held { name: name.to_owned(), holder: Holder::Volume }]))
    }

    pub async fn retire_volume(&self, project: &Project, name: &str) -> Result<(), DockerError> {
        (!name.is_empty()).then_some(()).ok_or_else(|| DockerError::Unanswered { subject: "volume name".to_owned() })?;
        match gone(self.inspect_volume(name).await)? {
            None => Ok(()),
            Some(held) if held.name == name && belongs(Some(&held.labels), project) && labelled(Some(&held.labels), Label::Session).is_none() => {
                ensure_unattached(self, name).await?;
                match self.remove_volume(name, None::<RemoveVolumeOptions>).await {
                    Ok(()) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => (),
                    Err(source @ Error::DockerResponseServerError { status_code: 409, message: _ }) => {
                        ensure_unattached(self, name).await?;
                        return Err(source.into());
                    }
                    Err(source) => match gone(self.inspect_volume(name).await) {
                        Ok(None) => return Ok(()),
                        _ => return Err(source.into()),
                    },
                }
                gone(self.inspect_volume(name).await)?.is_none().then_some(()).ok_or_else(|| DockerError::Present { subject: name.to_owned() })
            }
            Some(_) => Err(DockerError::Held(nev![Held { name: name.to_owned(), holder: Holder::Volume }])),
        }
    }
}

async fn ensure_unattached(docker: &Docker, name: &str) -> Result<(), DockerError> {
    let users = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(filters("volume", vec![name.to_owned()])), ..ListContainersOptions::default() })).await?;
    let ids = users.iter().map(identified).collect::<Result<BTreeSet<_>, _>>()?;
    let holders = ids.into_iter().map(|id| Held { name: name.to_owned(), holder: Holder::VolumeAttachment(id.to_owned()) }).collect();
    NEVec::try_from_vec(holders).map_or(Ok(()), |conflicts| Err(DockerError::Held(conflicts)))
}
