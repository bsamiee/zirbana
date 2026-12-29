use std::collections::HashMap;
use std::fs::File;
use std::path::Path;

use bollard::models::{HostConfig, Mount, MountType, MountVolumeOptions, Volume, VolumeCreateRequest};
use bollard::query_parameters::{ListVolumesOptions, RemoveVolumeOptions};
use futures::{StreamExt, TryStreamExt, stream};
use secrecy::{ExposeSecret, SecretSlice};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use zirbana_terminal::process::line;

use crate::client::Docker;
use crate::containers::exec::Limits;
use crate::containers::files::Upload;
use crate::containers::{is_active, mounted_volumes, summary_id, temporary};
use crate::errors::{Conflict, ConflictOwner, DockerError, allow_missing};
use crate::projects::{Namespace, Project, filters, plan::Resource, warn};

// --- [VALUES] --------------------------------------------------------------------------

const LOCAL_DRIVER: &str = "local";
const MOUNT: &str = "/volume";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn local_options(directory: &Path) -> Result<[(&str, &str); 3], core::str::Utf8Error> {
    let device = core::str::from_utf8(directory.as_os_str().as_encoded_bytes())?;
    Ok([("type", "none"), ("o", "bind"), ("device", device)])
}

impl Project {
    #[must_use]
    pub fn owns_volume(&self, volume: &Volume, directory: Option<&Path>) -> bool {
        self.matches(Some(&volume.labels))
            && volume.driver == LOCAL_DRIVER
            && match directory.map(local_options) {
                None => volume.options.is_empty(),
                Some(Ok(options)) => volume.options.len() == options.len() && options.into_iter().all(|(key, value)| volume.options.get(key).is_some_and(|held| held == value)),
                Some(Err(_)) => false,
            }
    }
}

impl temporary::Container {
    async fn find_volume_entries(&self, action: &[&str]) -> Result<Vec<u8>, DockerError> {
        let command = || ["find", MOUNT, "-mindepth", "1", "-maxdepth", "1"].into_iter().chain(action.iter().copied());
        self.run(command().map(str::to_owned).collect(), Limits { .. }).await?.success(|| line(command())).map_err(DockerError::exited(self.id()))
    }
}

impl Docker {
    pub async fn volume(&self, name: &str) -> Result<Option<Volume>, DockerError> { allow_missing(self.api().inspect_volume(name).await) }

    pub async fn named_volume(&self, project: &Project, name: String, identity: &str, directory: Option<&Path>) -> Result<Volume, DockerError> {
        let driver_opts = directory
            .map(local_options)
            .transpose()
            .map_err(|source| DockerError::malformed(format!("device path of volume `{name}` as UTF-8"), source))?
            .map(|options| options.map(|(key, value)| (key.to_owned(), value.to_owned())).into());
        let request = VolumeCreateRequest { name: Some(name), driver: Some(LOCAL_DRIVER.into()), labels: Some(project.volume_labels(identity)), driver_opts, ..VolumeCreateRequest::default() };
        self.ensure_volume(&project.namespace, request).await
    }

    pub async fn ensure_volume(&self, namespace: &Namespace, request: VolumeCreateRequest) -> Result<Volume, DockerError> {
        let name = request.name.as_deref().filter(|name| !name.is_empty()).ok_or_else(|| DockerError::missing("volume name"))?;
        let observed = match self.api().create_volume(request.clone()).await {
            Ok(held) => held,
            Err(refused) => self.volume(name).await.ok().flatten().ok_or_else(|| DockerError::from(refused))?,
        };
        let matches = observed.name == name
            && request.driver.as_deref().filter(|driver| !driver.is_empty()).is_none_or(|driver| observed.driver == driver)
            && (observed.driver != LOCAL_DRIVER || observed.options.len() == request.driver_opts.as_ref().map_or(0, HashMap::len))
            && request.driver_opts.iter().flatten().all(|(key, value)| observed.options.get(key) == Some(value));
        let owner = namespace.conflict(request.labels.as_ref(), Some(&observed.labels), ConflictOwner::Volume).or_else(|| (!matches).then_some(ConflictOwner::Volume));
        owner.map_or(Ok(observed), |owner| Err(Conflict { name: name.to_owned(), owner }.into()))
    }

    pub async fn remove_volume(&self, name: &str) -> Result<(), DockerError> { allow_missing(self.api().remove_volume(name, None::<RemoveVolumeOptions>).await).map(drop) }

    pub async fn remove_observed_volume(&self, observed: &Volume) -> Result<(), DockerError> {
        match self.volume(&observed.name).await? {
            None => Ok(()),
            Some(held) if same_volume(observed, &held) => self.remove_volume(&observed.name).await,
            Some(_) => Err(DockerError::InputChanged { resource: Resource::Volume(observed.name.clone()) }),
        }
    }

    pub async fn volume_has_entries(&self, project: &Project, name: &str) -> Result<bool, DockerError> {
        self.with_volume(project, &self.required_volume(name).await?, true, async |helper| helper.find_volume_entries(&["-print", "-quit"]).await.map(|listed| !listed.is_empty())).await
    }

    pub async fn read_volume_file(&self, project: &Project, name: &str, path: &str) -> Result<Option<SecretSlice<u8>>, DockerError> {
        self.with_volume(project, &self.required_volume(name).await?, true, async |helper| {
            let path = format!("{MOUNT}/{path}");
            self.read_file(&project.namespace, helper.id(), &path, Limits { .. }).await.map(|contents| contents.map(Into::into))
        })
        .await
    }

    pub async fn write_volume_file(&self, project: &Project, name: &str, path: &str, bytes: SecretSlice<u8>) -> Result<(), DockerError> {
        self.with_volume(project, &self.required_volume(name).await?, false, async |helper| {
            let path = format!("{MOUNT}/{path}");
            let held = self.read_file(&project.namespace, helper.id(), &path, Limits { .. }).await?;
            match held {
                Some(held) if held.as_slice() == bytes.expose_secret() => Ok(()),
                _ => self.replace_file(&project.namespace, helper.id(), Upload { path, bytes, .. }).await,
            }
        })
        .await
    }

    pub async fn archive_volume(&self, project: &Project, volume: &Volume, output: File) -> Result<u64, DockerError> {
        self.require_volume(volume).await?;
        self.with_volume(project, volume, true, async |helper| {
            let mut output = tokio::fs::File::from_std(output);
            let bytes = self.download_archive(helper.id(), &format!("{MOUNT}/."), &mut output).await?;
            output.flush().await?;
            Ok(bytes)
        })
        .await
    }

    pub async fn extract_volume(&self, project: &Project, volume: &Volume, contents: File) -> Result<(), DockerError> {
        self.require_volume(volume).await?;
        let mut contents = tokio::fs::File::from_std(contents);
        contents.rewind().await?;
        self.with_volume(project, volume, false, async |helper| {
            helper.find_volume_entries(&["-exec", "rm", "-rf", "--", "{}", "+"]).await?;
            self.upload_archive(helper.id(), MOUNT, contents).await
        })
        .await
    }

    pub async fn volume_consumers(&self, name: &str) -> Result<Vec<(String, bool)>, DockerError> {
        let found = self.containers(filters("volume", vec![name.to_owned()])).await?;
        stream::iter(found)
            .map(Ok::<_, DockerError>)
            .try_filter_map(async |summary| {
                let container = self.container(summary_id(&summary)?).await?.filter(|observed| mounted_volumes(observed).any(|volume| volume == name));
                Ok(summary.id.zip(container.as_ref().map(is_active)))
            })
            .try_collect()
            .await
    }

    async fn required_volume(&self, name: &str) -> Result<Volume, DockerError> { self.volume(name).await?.ok_or_else(|| DockerError::missing(format!("volume {name}"))) }

    pub(crate) async fn require_volume(&self, observed: &Volume) -> Result<(), DockerError> {
        self.volume(&observed.name).await?.is_some_and(|held| same_volume(observed, &held)).ok_or_else(|| DockerError::InputChanged { resource: Resource::Volume(observed.name.clone()) })
    }

    async fn with_volume<T>(&self, project: &Project, volume: &Volume, read_only: bool, work: impl AsyncFnOnce(&temporary::Container) -> Result<T, DockerError>) -> Result<T, DockerError> {
        let name = &volume.name;
        project.conflict(Some(&volume.labels), ConflictOwner::Volume).map_or(Ok(()), |owner| Err(Conflict { name: name.to_owned(), owner }))?;
        let source = Mount {
            typ: Some(MountType::VOLUME),
            source: Some(volume.name.clone()),
            target: Some(MOUNT.to_owned()),
            read_only: Some(read_only),
            volume_options: Some(MountVolumeOptions { no_copy: Some(true), ..MountVolumeOptions::default() }),
            ..Mount::default()
        };
        let host = HostConfig { mounts: Some(vec![source]), network_mode: Some("none".to_owned()), ..HostConfig::default() };
        temporary::Container::with_curl(self, &project.namespace, host)
            .await?
            .scoped(async |helper| {
                self.require_volume(volume).await?;
                work(helper).await
            })
            .await
    }

    pub(crate) async fn volumes(&self, filters: HashMap<String, Vec<String>>) -> Result<Vec<Volume>, DockerError> { Ok(self.volume_inventory(filters).await?.0) }

    pub async fn volume_inventory(&self, filters: HashMap<String, Vec<String>>) -> Result<(Vec<Volume>, bool), DockerError> {
        let listed = self.api().list_volumes(Some(ListVolumesOptions { filters: Some(filters) })).await?;
        let warnings = listed.warnings.unwrap_or_default();
        let is_complete = warnings.iter().all(String::is_empty);
        warn("volumes", warnings);
        Ok((listed.volumes.unwrap_or_default(), is_complete))
    }
}

#[must_use]
pub fn same_volume(observed: &Volume, held: &Volume) -> bool {
    observed.name == held.name
        && observed.created_at == held.created_at
        && observed.driver == held.driver
        && observed.mountpoint == held.mountpoint
        && observed.labels == held.labels
        && observed.options == held.options
        && observed.scope == held.scope
}
