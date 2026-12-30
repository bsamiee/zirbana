use std::collections::HashMap;
use std::fs::File;
use std::path::Path;

use bollard::models::{HostConfig, Mount, MountType, MountVolumeOptions, MountVolumeOptionsDriverConfig, Volume, VolumeCreateRequest};
use bollard::query_parameters::{ListVolumesOptions, RemoveVolumeOptions};
use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretSlice};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use zirbana_terminal::process::line;

use crate::client::{Docker, filters, warn};
use crate::containers::exec::Limits;
use crate::containers::files::{FileUpdate, Upload};
use crate::containers::{Container, specification::ContainerSpec, summary_id, temporary};
use crate::errors::{DockerError, allow_missing, decode};
use crate::ownership::{Conflict, ConflictOwner, Namespace, Project, Resource};

// --- [VALUES] --------------------------------------------------------------------------

const LOCAL_DRIVER: &str = "local";
const MOUNT: &str = "/volume";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Extracted {
    pub files: u64,
    pub bytes: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

pub fn directory(path: &Path) -> Result<MountVolumeOptionsDriverConfig, DockerError> {
    let device = core::str::from_utf8(path.as_os_str().as_encoded_bytes()).map_err(|source| DockerError::malformed(format!("`{}` as UTF-8 for a volume", path.display()), source))?;
    let options = [("type", "none"), ("o", "bind"), ("device", device)].map(|(option, value)| (option.to_owned(), value.to_owned()));
    Ok(MountVolumeOptionsDriverConfig { name: Some(LOCAL_DRIVER.to_owned()), options: Some(options.into()) })
}

impl Project {
    #[must_use]
    pub fn volume(&self, name: String, identity: &str, driver: Option<MountVolumeOptionsDriverConfig>) -> VolumeCreateRequest {
        let MountVolumeOptionsDriverConfig { name: driver, options: driver_opts } = driver.unwrap_or_default();
        VolumeCreateRequest { name: Some(name), driver, driver_opts, labels: Some(self.volume_labels(identity)), ..VolumeCreateRequest::default() }
    }

    #[must_use]
    pub fn owns_volume(&self, volume: &Volume, driver: Option<&MountVolumeOptionsDriverConfig>) -> bool {
        let driver = driver.cloned().unwrap_or_else(|| MountVolumeOptionsDriverConfig { name: Some(LOCAL_DRIVER.to_owned()), options: None });
        self.matches(Some(&volume.labels)) && difference(&self.volume(volume.name.clone(), "", Some(driver)), volume).is_none()
    }
}

pub(crate) fn stated(project: &Project, spec: &ContainerSpec) -> impl Iterator<Item = VolumeCreateRequest> {
    let mounts = spec.body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).filter(|mount| mount.typ == Some(MountType::VOLUME));
    spec.volumes().map(move |name| {
        let options = mounts.clone().find(|mount| mount.source.as_deref() == Some(name)).and_then(|mount| mount.volume_options.clone()).unwrap_or_default();
        let request = project.volume(name.to_owned(), &spec.identity, options.driver_config);
        VolumeCreateRequest { labels: Some(options.labels.into_iter().chain(request.labels).flatten().collect()), ..request }
    })
}

pub(crate) fn difference(request: &VolumeCreateRequest, volume: &Volume) -> Option<ConflictOwner> {
    let driver = request.driver.as_deref().filter(|driver| !driver.is_empty());
    let options = request.driver_opts.iter().flatten().filter(|(option, value)| volume.options.get(*option) == Some(*value)).count();
    let stated = request.driver_opts.as_ref().map_or(0, HashMap::len);
    let differs = driver.is_some_and(|driver| driver != volume.driver).then_some("Driver");
    let is_compared = driver.is_some() || request.driver_opts.is_some();
    let changed = (is_compared && (options != stated || volume.driver == LOCAL_DRIVER && volume.options.len() != stated)).then_some("Options");
    NEVec::try_from_vec([differs, changed].into_iter().flatten().map(str::to_owned).collect()).map(ConflictOwner::VolumeSettings)
}

// --- [LIFECYCLE]

impl temporary::Container {
    async fn find_volume_entries(&self, action: &[&str]) -> Result<Vec<u8>, DockerError> {
        let command = || ["find", MOUNT, "-mindepth", "1", "-maxdepth", "1"].into_iter().chain(action.iter().copied());
        self.run(command().map(str::to_owned).collect(), Limits { .. }).await?.success(|| line(command())).map_err(DockerError::exited(self.id()))
    }
}

impl Docker {
    pub async fn volume(&self, name: &str) -> Result<Option<Volume>, DockerError> { allow_missing(self.api().inspect_volume(name).await) }

    pub async fn ensure_volume(&self, namespace: &Namespace, request: VolumeCreateRequest) -> Result<Volume, DockerError> {
        let name = request.name.as_deref().filter(|name| !name.is_empty()).ok_or_else(|| DockerError::missing("volume name"))?;
        let volume = match self.api().create_volume(request.clone()).await {
            Ok(volume) => volume,
            Err(refused) => self.volume(name).await.ok().flatten().ok_or_else(|| DockerError::from(refused))?,
        };
        let owner = namespace.conflict(request.labels.as_ref(), Some(&volume.labels), ConflictOwner::Volume).or_else(|| difference(&request, &volume));
        owner.map_or(Ok(volume), |owner| Err(Conflict { name: name.to_owned(), owner }.into()))
    }

    pub async fn remove_volume(&self, name: &str) -> Result<(), DockerError> { allow_missing(self.api().remove_volume(name, None::<RemoveVolumeOptions>).await).map(drop) }

    pub async fn remove_observed_volume(&self, observed: &Volume) -> Result<(), DockerError> {
        match self.volume(&observed.name).await? {
            None => Ok(()),
            Some(held) if identity(observed) == identity(&held) => self.remove_volume(&observed.name).await,
            Some(_) => Err(DockerError::InputChanged { resource: Resource::Volume(observed.name.clone()) }),
        }
    }

    pub async fn volume_has_entries(&self, project: &Project, name: &str, subpath: Option<&str>) -> Result<bool, DockerError> {
        self.with_volume(project, (&self.required_volume(name).await?, subpath), true, async |helper| helper.find_volume_entries(&["-print", "-quit"]).await.map(|listed| !listed.is_empty())).await
    }

    pub async fn volume_bytes(&self, project: &Project, volume: &Volume, subpath: Option<&str>) -> Result<u64, DockerError> {
        const KIBIBYTE: u64 = 1 << 10;
        let command = ["du", "-s", "-k", MOUNT];
        let measured = self.with_volume(project, (volume, subpath), true, async |helper| {
            let answer = helper.run(command.map(str::to_owned).into(), Limits { .. }).await?;
            answer.success(|| line(command)).map_err(DockerError::exited(helper.id()))
        });
        let measured = measured.await?;
        let blocks = String::from_utf8_lossy(&measured).split_ascii_whitespace().next().unwrap_or_default().parse::<u64>();
        blocks.map(|blocks| blocks.saturating_mul(KIBIBYTE)).map_err(|source| DockerError::malformed(format!("size of volume `{}`", volume.name), source))
    }

    pub async fn read_volume_file(&self, project: &Project, name: &str, subpath: Option<&str>, path: &str) -> Result<Option<SecretSlice<u8>>, DockerError> {
        self.with_volume(project, (&self.required_volume(name).await?, subpath), true, async |helper| {
            let path = format!("{MOUNT}/{path}");
            self.read_file(&project.namespace, helper.id(), &path, Limits { .. }).await.map(|contents| contents.map(Into::into))
        })
        .await
    }

    pub async fn write_volume_file(&self, project: &Project, name: &str, subpath: Option<&str>, path: &str, bytes: SecretSlice<u8>) -> Result<(), DockerError> {
        self.with_volume(project, (&self.required_volume(name).await?, subpath), false, async |helper| {
            let path = format!("{MOUNT}/{path}");
            let held = self.read_file(&project.namespace, helper.id(), &path, Limits { .. }).await?;
            match held {
                Some(held) if held.as_slice() == bytes.expose_secret() => Ok(()),
                _ => self.update_files(&project.namespace, helper.id(), &FileUpdate { uploads: vec![Upload { path, bytes, .. }], .. }).await,
            }
        })
        .await
    }

    pub async fn archive_volume(&self, project: &Project, volume: &Volume, subpath: Option<&str>, output: File) -> Result<u64, DockerError> {
        self.require_volume(volume).await?;
        self.with_volume(project, (volume, subpath), true, async |helper| {
            let mut output = tokio::fs::File::from_std(output);
            let bytes = self.download_archive(helper.id(), &format!("{MOUNT}/."), &mut output).await?;
            output.flush().await?;
            Ok(bytes)
        })
        .await
    }

    pub async fn extract_volume(&self, project: &Project, volume: &Volume, subpath: Option<&str>, contents: File) -> Result<(), DockerError> {
        self.require_volume(volume).await?;
        let mut contents = tokio::fs::File::from_std(contents);
        contents.rewind().await?;
        self.with_volume(project, (volume, subpath), false, async |helper| {
            helper.find_volume_entries(&["-exec", "rm", "-rf", "--", "{}", "+"]).await?;
            self.upload_archive(helper.id(), MOUNT, contents).await
        })
        .await
    }

    pub async fn rehearse_extraction(&self, namespace: &Namespace, contents: File) -> Result<Extracted, DockerError> {
        const MEASURE: &str = r#"set -o pipefail
find "$0" -type f -exec stat -c %s {} + | awk '{ bytes += $1 } END { printf "{\"files\":%d,\"bytes\":%.0f}", NR, bytes }'"#;
        let mut contents = tokio::fs::File::from_std(contents);
        contents.rewind().await?;
        let unnamed = Mount { typ: Some(MountType::VOLUME), target: Some(MOUNT.to_owned()), ..Mount::default() };
        let measuring = async |helper: &temporary::Container| {
            self.upload_archive(helper.id(), MOUNT, contents).await?;
            let command = ["sh", "-c", MEASURE, MOUNT];
            let measured = helper.run(command.map(str::to_owned).into(), Limits { .. }).await?;
            decode("size of the extracted files", &measured.success(|| line(command)).map_err(DockerError::exited(helper.id()))?)
        };
        temporary::Container::with_curl(self, namespace, holding(unnamed)).await?.scoped(measuring).await
    }

    pub async fn volume_consumers(&self, name: &str) -> Result<Vec<(String, bool)>, DockerError> {
        let found = self.containers(filters("volume", vec![name.to_owned()])).await?;
        stream::iter(found)
            .map(Ok::<_, DockerError>)
            .try_filter_map(async |summary| {
                let container = self.container(summary_id(&summary)?).await?.filter(|container| container.volumes().any(|volume| volume == name));
                Ok(summary.id.zip(container.as_ref().map(Container::is_active)))
            })
            .try_collect()
            .await
    }

    pub(crate) async fn require_idle_volumes(&self, spec: &ContainerSpec) -> Result<(), DockerError> {
        for name in spec.volumes() {
            let active = self.volume_consumers(name).await?.into_iter().find(|(_, is_active)| *is_active);
            active.map_or(Ok(()), |(container, _)| Err(DockerError::VolumeInUse { volume: name.to_owned(), container }))?;
        }
        Ok(())
    }

    async fn required_volume(&self, name: &str) -> Result<Volume, DockerError> { self.volume(name).await?.ok_or_else(|| DockerError::missing(format!("volume {name}"))) }

    pub(crate) async fn require_volume(&self, observed: &Volume) -> Result<(), DockerError> {
        self.volume(&observed.name).await?.is_some_and(|held| identity(observed) == identity(&held)).ok_or_else(|| DockerError::InputChanged { resource: Resource::Volume(observed.name.clone()) })
    }

    async fn with_volume<T>(
        &self,
        project: &Project,
        (volume, subpath): (&Volume, Option<&str>),
        read_only: bool,
        work: impl AsyncFnOnce(&temporary::Container) -> Result<T, DockerError>,
    ) -> Result<T, DockerError> {
        let name = &volume.name;
        project.conflict(Some(&volume.labels), ConflictOwner::Volume).map_or(Ok(()), |owner| Err(Conflict { name: name.to_owned(), owner }))?;
        let source = Mount {
            typ: Some(MountType::VOLUME),
            source: Some(volume.name.clone()),
            target: Some(MOUNT.to_owned()),
            read_only: Some(read_only),
            volume_options: Some(MountVolumeOptions { no_copy: Some(true), subpath: subpath.map(str::to_owned), ..MountVolumeOptions::default() }),
            ..Mount::default()
        };
        temporary::Container::with_curl(self, &project.namespace, holding(source))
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

fn holding(volume: Mount) -> HostConfig { HostConfig { mounts: Some(vec![volume]), network_mode: Some("none".to_owned()), ..HostConfig::default() } }

#[must_use]
pub fn identity(volume: &Volume) -> impl Serialize + PartialEq + '_ { (&volume.name, &volume.created_at, &volume.driver, &volume.mountpoint, &volume.labels, &volume.options, &volume.scope) }
