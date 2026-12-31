use core::num::NonZero;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use bollard::models::{ChangeType, ContainerCreateBody, FilesystemChange, HostConfig, Mount, MountPoint, MountType, MountVolumeOptions, NetworkingConfig, PortBinding};
use uuid::Uuid;

use super::records::{Receipt, Role, aside_name};
use crate::client::ProjectClient;
use crate::containers::Container;
use crate::containers::specification::ContainerSpec;
use crate::containers::succession::{is_same_storage, paths_overlap};
use crate::errors::{DockerError, decode};
use crate::networks::joined;
use crate::ownership::{Label, Project};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INHERITANCE]

pub(super) fn inherit_storage(spec: &ContainerSpec, mut body: ContainerCreateBody, storage: &[Mount], previous: &[MountPoint], archived: &[PathBuf]) -> Result<ContainerCreateBody, DockerError> {
    let mounts = inherited_mounts(body.host_config.get_or_insert_default(), storage, previous);
    let shared = mounts.iter().filter(|mount| previous.iter().any(|mounted| is_same_storage(mount, mounted))).filter_map(|mount| mount.target.as_deref()).collect::<Vec<_>>();
    let written = spec.uploads.iter().map(|upload| Path::new(&upload.path)).chain(archived.iter().map(PathBuf::as_path)).map(|path| Path::new("/").join(path));
    let overwriting = written.into_iter().find(|path| shared.iter().any(|target| path.starts_with(target)));
    overwriting.map_or(Ok(body), |path| Err(DockerError::Occupied { name: spec.name.clone(), path: path.display().to_string(), holder: "predecessor" }))
}

fn inherited_mounts<'host>(host: &'host mut HostConfig, storage: &[Mount], previous: &[MountPoint]) -> &'host [Mount] {
    let volumes = previous.iter().filter(|mounted| mounted.typ.as_deref() == Some("volume"));
    let mounted_at = |target: Option<&str>| volumes.clone().find(|volume| volume.destination.as_deref().map(Path::new) == target.map(Path::new));
    let earlier = |mount: &Mount| match (mount.typ, &mount.source) {
        (Some(MountType::VOLUME), Some(source)) => volumes.clone().find(|volume| volume.name.as_ref() == Some(source)),
        (Some(MountType::VOLUME), None) => mounted_at(mount.target.as_deref()),
        _ => None,
    };
    let declared = host.mounts.take().unwrap_or_default();
    let bound = host.binds.iter().flatten().map(|bind| bind.split(':').nth(1).unwrap_or(bind));
    let in_memory = host.tmpfs.iter().flat_map(HashMap::keys).map(String::as_str);
    let taken = declared.iter().filter_map(|mount| mount.target.as_deref()).chain(bound).chain(in_memory).map(Path::new).collect::<BTreeSet<_>>();
    let open = storage.iter().filter(|mount| mount.target.as_deref().is_some_and(|target| !taken.contains(Path::new(target))));
    let added = open.filter_map(|mount| match mounted_at(mount.target.as_deref()) {
        Some(volume) => Some(Mount { source: None, volume_options: None, read_only: volume.rw.map(|is_writable| !is_writable), ..mount.clone() }),
        None => mount.source.is_some().then(|| mount.clone()),
    });
    let added = added.collect::<Vec<_>>();
    let mounts = declared.into_iter().chain(added).map(|mount| match earlier(&mount) {
        Some(volume) => {
            let options = MountVolumeOptions { no_copy: Some(true), ..mount.volume_options.unwrap_or_default() };
            Mount { source: volume.name.clone(), volume_options: Some(options), ..mount }
        }
        None => mount,
    });
    host.mounts.insert(mounts.collect())
}

// --- [COPIES]

fn copied(project: &Project, container: &Container, transaction: Uuid) -> Result<ContainerCreateBody, DockerError> {
    let Container { id, name, inspection, .. } = container;
    let (config, host) = (inspection.config.clone().unwrap_or_default(), inspection.host_config.clone().unwrap_or_default());
    let borrows_network = host.network_mode.as_deref().is_some_and(|mode| mode.starts_with("container:"));
    let defaults = decode(name, &serde_json::to_vec(&config)?)?;
    let earlier = container.labels().and_then(|labels| Receipt::read(project, labels)).map_or_default(|receipt| receipt.renews);
    let receipt = Receipt { transaction, position: 0, keeps_predecessor: false, predecessor: None, renews: earlier.into_iter().chain([id.clone()]).collect() };
    let labels = container.labels().cloned().into_iter().flatten().chain(project.namespace.keyed([(Label::Replacement, serde_json::to_string(&receipt)?)]));
    let previous = inspection.mounts.as_deref().unwrap_or_default();
    let volumes = previous.iter().filter(|mount| mount.typ.as_deref() == Some("volume"));
    let storage = volumes.map(|mount| Mount { typ: Some(MountType::VOLUME), target: mount.destination.clone(), ..Mount::default() }).collect::<Vec<_>>();
    let mut host = HostConfig { binds: host.binds.map(|binds| binds.into_iter().filter(|bind| bind.contains(':')).collect()), ..host };
    inherited_mounts(&mut host, &storage, previous);
    Ok(ContainerCreateBody {
        hostname: config.hostname.filter(|hostname| !borrows_network && host.uts_mode.as_deref() != Some("host") && !id.starts_with(hostname)),
        exposed_ports: config.exposed_ports.filter(|_| !borrows_network),
        entrypoint: Some(config.entrypoint.unwrap_or_default()),
        image: inspection.image.clone(),
        labels: Some(labels.collect()),
        host_config: Some(host),
        networking_config: Some(NetworkingConfig { endpoints_config: Some(joined(container).collect()) }),
        ..defaults
    })
}

impl ProjectClient {
    pub(super) async fn copy(&self, id: &str, name: &str, transaction: Uuid, taken: &BTreeSet<NonZero<u16>>) -> Result<String, DockerError> {
        let (namespace, former) = (&self.project.namespace, self.container(id).await?.ok_or_else(|| DockerError::missing(name))?);
        let (inspection, mut body) = (&former.inspection, copied(&self.project, &former, transaction)?);
        let bindings = body.host_config.iter_mut().flat_map(|host| host.port_bindings.iter_mut().flat_map(HashMap::values_mut)).flatten().flatten();
        let is_taken = |binding: &&mut PortBinding| binding.host_port.as_deref().and_then(|port| port.parse::<NonZero<u16>>().ok()).is_some_and(|port| taken.contains(&port));
        bindings.filter(is_taken).for_each(|binding| binding.host_port = None);
        let drawn = self.assign_ports(body.host_config.as_mut()).await?;
        let kept = former.drawn_ports(namespace).filter(|port| !taken.contains(port));
        body.labels.get_or_insert_default().extend(namespace.drawn(drawn.into_iter().chain(kept)));
        let is_read_only = inspection.host_config.as_ref().is_some_and(|host| host.readonly_rootfs == Some(true));
        let previous = inspection.mounts.as_deref().unwrap_or_default();
        let copy = self.create_named(&BTreeSet::new(), &aside_name(&self.project, transaction, Role::Incoming, 0, name), body).await?;
        let copying = async {
            let changes = if is_read_only { None } else { self.api().container_changes(id).await? };
            let [folders, paths] = changed_paths(changes.as_deref().unwrap_or_default(), previous);
            self.copy_files(id, &copy, &folders, &paths).await
        };
        DockerError::undone(copying.await, self.stop_and_remove(&copy)).await.map(|()| copy)
    }
}

fn changed_paths<'changes>(changes: &'changes [FilesystemChange], mounted: &[MountPoint]) -> [Vec<&'changes str>; 2] {
    let lies_within = |inner: &str, outer: &str| inner != outer && Path::new(inner).starts_with(outer);
    let targets = mounted.iter().filter_map(|mount| mount.destination.as_deref()).collect::<Vec<_>>();
    let is_apart = |path: &&str| !targets.iter().any(|target| paths_overlap(Path::new(target), Path::new(path)));
    let of_kind = |kind: ChangeType| changes.iter().filter(move |change| change.kind == kind).map(|change| change.path.as_str());
    let folders = of_kind(ChangeType::_1).filter(|path| targets.iter().any(|target| lies_within(target, path))).collect();
    let added = of_kind(ChangeType::_1).filter(is_apart).collect::<BTreeSet<_>>();
    let whole = added.iter().copied().filter(|path| path.rsplit_once('/').is_none_or(|(folder, _)| !added.contains(folder)));
    let modified = of_kind(ChangeType::_0).filter(is_apart).filter(|path| !changes.iter().any(|change| lies_within(&change.path, path)));
    [folders, whole.chain(modified).collect()]
}
