use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use bollard::models::{ContainerCreateBody, HostConfig, Mount};
use futures::future::OptionFuture;
use uuid::Uuid;
use zirbana::file::MountPath;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::volume::{Access, Storage, Volume};
use zirbana_accounts::{ObjectReference, Owner};
use zirbana_docker::containers::temporary::{self, IMAGES};
use zirbana_docker::{Docker, DockerError, Label, Project, projects::Observation, volumes};
use zirbana_machine::{Machine, facts::storage};
use zirbana_volumes::catalog::{self, Catalog, Entry};
use zirbana_volumes::{Contents, Permissions, mounts};

use self::records::{Filesystem, Receipt};
use self::selection::Selection;
use crate::changes::{DesiredAction, DesiredChange};
use crate::errors::refused;
use crate::host::ownership::NAMESPACE;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::while_locked;
use crate::machines::removal::Inventory;
use crate::machines::storage::filesystems;
use crate::state::volumes::{Mounts, NamedStorage, NamedVolume, VolumeEntry, VolumeSource, Volumes, created};
use crate::state::{Claim, Snapshot, work};
use crate::{DeploymentError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod claims;
pub(crate) mod permissions;
pub(crate) mod records;
mod selection;
pub(crate) mod shared;
pub mod transfer;
pub(crate) mod users;
pub mod versions;

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "v";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Host<'host> {
    pub name: Option<&'host Id<{ Kind::Machine }>>,
    pub machine: &'host Machine,
    pub home: EngineHome<'host>,
}

#[derive(Debug)]
pub struct Declaration<'run, M> {
    pub state: &'run Snapshot,
    pub project: &'run Project,
    pub docker: &'run Docker,
    pub observed: &'run Observation,
    pub volume: &'run Volume<M>,
    pub request: Uuid,
}

impl<M> Declaration<'_, M> {
    pub async fn open(&self, host: Host<'_>, mounted: Option<(&ObjectReference, &mounts::Mount)>) -> Result<NamedVolume, DeploymentError> {
        let Host { name, machine, home } = host;
        match (&self.volume.storage, mounted.zip(name)) {
            (None, _) => while_locked(machine, home, self.open_on_machine(host)).await,
            (Some(Storage::Filesystem(filesystem)), _) => Err(self.refuse(format!("stands on {filesystem}, which each of its machines mounts"))),
            (Some(Storage::Disk(disk)), None) => Err(self.refuse(format!("needs {disk}, which is not mounted"))),
            (Some(Storage::Disk(disk)), Some(((object, mount), on))) => {
                let filesystem = Filesystem::new(object, mount);
                let open = async |catalog: Catalog<Receipt<Filesystem>>| self.open_on_disk((disk, on), &filesystem, mount, catalog).await;
                mount.catalog(machine, open).await
            }
        }
    }

    fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&(&self.volume.id).into(), reason) }

    async fn open_on_machine(&self, Host { name: on, machine, home }: Host<'_>) -> Result<NamedVolume, DeploymentError> {
        let receipts = Receipt::read_all(machine, home, &self.observed.volumes).await?;
        let selection = self.select(&receipts, None)?;
        let current = self.docker.volume(&selection.name).await?;
        RecordError::retained(selection.record.and_then(|recorded| recorded.refusal(current.as_ref())))?;
        selection.require_unchanged(self.project, current.as_ref(), None)?;
        let Selection { name, identity, .. } = selection;
        let volume = match current {
            Some(volume) => volume,
            None => self.docker.ensure_volume(&self.project.namespace, self.project.volume(name.clone(), &name, None)).await?,
        };
        let created = created(&volume).ok_or_else(|| self.refuse("Docker supplied no creation time to identify this volume"))?;
        let permissions = permissions::due(self.state, self.volume)?;
        OptionFuture::from(permissions.as_ref().map(|permissions| permissions::give(self.docker, volume.name.clone(), permissions))).await.transpose()?;
        Receipt { volume: name, identity: identity.clone(), origin: created }.save(machine, home).await?;
        Ok(NamedVolume { volume: volume.name, archive: identity.archive, storage: NamedStorage::Machine { machine: on.cloned(), created } })
    }

    async fn open_on_disk(
        &self,
        (disk, on): (&Id<{ Kind::Disk }>, &Id<{ Kind::Machine }>),
        filesystem: &Filesystem,
        mount: &mounts::Mount,
        catalog: Catalog<Receipt<Filesystem>>,
    ) -> Result<NamedVolume, DeploymentError> {
        let receipts = || catalog.owners().map(|(_, receipt)| receipt);
        receipts().all(|receipt| receipt.origin == *filesystem).ok_or_else(|| self.refuse("the disk or filesystem differs from the one in its volume catalog"))?;
        let selection = self.select(receipts(), Some(&mount.path))?;
        let Selection { name, identity, .. } = &selection;
        let id = request(self.project, name).ok_or_else(|| self.refuse(format!("volume {name} has no name of a directory on its disk")))?;
        let directory = Owner::name(DIRECTORY, id);
        (catalog.owner(&directory) == selection.receipt.as_ref()).ok_or_else(|| self.refuse(format!("volume {name} and the catalog of its disk disagree about its directory")))?;
        let orphan = catalog.unrecorded().find(|name| Owner::named(DIRECTORY, name).is_some()).map(str::to_owned);
        let paths = [mount.directory(id)];
        let inventory = Inventory::read(self.docker).await?;
        RecordError::retained(inventory.sharing(name, &paths).map(|volume| format!("Docker volume {} also mounts the directory of {}", volume.name, self.volume.id)))?;
        let current = inventory.volume(name);
        selection.require_unchanged(self.project, current, Some(&mount.directory(id)))?;
        let receipt = Receipt { volume: name.clone(), identity: identity.clone(), origin: filesystem.clone() };
        let permissions = permissions::due(self.state, self.volume)?;
        let entry = catalog.entry(directory.as_str()).await?;
        let volume = match selection {
            Selection { receipt: Some(_), .. } => entry.owned()?.assign(receipt).await?,
            Selection { record: Some(_), .. } => return Err(self.refuse(format!("the catalog of the disk has no record of its directory {directory}"))),
            Selection { observed: Some(_), .. } => {
                let mut mounts = inventory.containers.iter().flat_map(|container| container.mounts.iter().flatten());
                let is_mounted = mounts.any(|mount| mount.name.as_ref() != Some(name) && mount.source.as_ref().is_some_and(|source| overlaps(&paths, Path::new(source))));
                (!is_mounted).ok_or_else(|| self.refuse("a container also mounts the unregistered disk directory"))?;
                match entry {
                    Entry::Unrecorded(entry) => entry.adopt(receipt).await?,
                    entry => entry.owned()?.assign(receipt).await?,
                }
            }
            Selection { .. } => {
                orphan.map_or(Ok(()), |name| Err(self.refuse(format!("disk directory {name} has no owner. Restore its record or Docker mount before creating a volume"))))?;
                match entry {
                    Entry::Vacant(entry) => entry.create(id, Contents::Data, permissions.as_ref().unwrap_or(&Permissions { .. }), receipt).await?,
                    entry => entry.owned()?.volume(),
                }
            }
        };
        let catalog::Volume::Data(data) = volume else { return Err(self.refuse(format!("directory {directory} holds versions"))) };
        OptionFuture::from(permissions.as_ref().map(|permissions| data.permit(permissions))).await.transpose()?;
        self.docker.ensure_volume(&self.project.namespace, self.project.volume(name.clone(), name, Some(volumes::directory(&mount.directory(id))?))).await?;
        let storage = NamedStorage::Disk { disk: disk.clone(), directory: id, folder: data.folder(), machine: on.clone() };
        Ok(NamedVolume { volume: name.clone(), archive: identity.archive.clone(), storage })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn prefix(project: &Project) -> String { project.container_name(format_args!("{}.", Kind::Volume)) }

fn allocation<'name>(prefix: &str, volume: &'name str) -> Option<(&'name str, &'name str)> {
    let name = volume.strip_prefix(prefix)?;
    Some(name.split_once('.').unwrap_or((name, "0")))
}

pub(crate) fn name(project: &Project, volumes: &Volumes, id: &Id<{ Kind::Volume }>) -> String {
    volumes.named.get(id).map_or_else(|| available(&prefix(project), id.name(), volumes, &[]), |recorded| recorded.volume.clone())
}

fn available(prefix: &str, name: &Name, recorded: &Volumes, observed: &[bollard::models::Volume]) -> String {
    let volumes = recorded.iter().map(VolumeEntry::name).chain(observed.iter().map(|volume| volume.name.as_str()));
    let allocations = volumes.filter_map(|volume| allocation(prefix, volume)).filter(|(allocated, _)| *allocated == name.as_ref());
    let numbers = allocations.filter_map(|(_, number)| number.parse::<usize>().ok()).collect::<BTreeSet<_>>();
    match (0..).zip(numbers).take_while(|(next, number)| next == number).count() {
        0 => format!("{prefix}{name}"),
        next => format!("{prefix}{name}.{next}"),
    }
}

fn request(project: &Project, volume: &str) -> Option<Uuid> { allocation(&prefix(project), volume)?.1.parse().ok() }

fn matches(project: &Project, volume: &bollard::models::Volume, directory: Option<&Path>) -> bool {
    let is_mounted = directory.map(volumes::directory).transpose().is_ok_and(|driver| project.owns_volume(volume, driver.as_ref()));
    let label = |key| project.namespace.value(Some(&volume.labels), key);
    let is_allocated = directory.and_then(Path::file_name) == request(project, &volume.name).map(|request| OsString::from(request.to_string())).as_deref();
    is_allocated && label(Label::Name) == Some(volume.name.as_str()) && label(Label::Folder) == project.folder.as_deref() && is_mounted
}

// --- [MOUNTS]

pub(crate) fn source(project: &Project, volumes: &Volumes, id: &Id<{ Kind::Volume }>) -> VolumeSource {
    volumes.named.get(id).map_or_else(|| VolumeSource::whole(name(project, volumes, id)), NamedVolume::source)
}

pub(crate) fn mounts(project: &Project, volumes: &Volumes, paths: &BTreeMap<MountPath, Id<{ Kind::Volume }>>) -> Vec<Mount> {
    paths.iter().map(|(target, volume)| source(project, volumes, volume).mount(target.to_string())).collect()
}

pub(crate) async fn holding(docker: &Docker, mount: Mount) -> Result<temporary::Container, DockerError> {
    let image = docker.acquire(&IMAGES.curl, None).await?.id.to_string();
    let host = HostConfig { mounts: Some(vec![mount]), network_mode: Some("none".to_owned()), ..HostConfig::default() };
    let body = ContainerCreateBody { image: Some(image), user: Some("0".to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
    temporary::Container::start(docker, &NAMESPACE, body, None).await
}

pub(crate) async fn filesystem(docker: &Docker, volume: &bollard::models::Volume) -> Result<storage::Filesystem, DeploymentError> {
    let path = device(volume).unwrap_or_else(|| Path::new(&volume.mountpoint));
    Ok(storage::Filesystem::observe(&records::machine(docker).root(), path).await?)
}

fn device(volume: &bollard::models::Volume) -> Option<&Path> { volume.options.get("device").map(Path::new) }

pub(crate) fn overlaps(paths: &[PathBuf], source: &Path) -> bool {
    let is_indirect = source.components().any(|part| part == Component::ParentDir);
    source.is_absolute() && paths.iter().any(|path| is_indirect || path.starts_with(source) || source.starts_with(path))
}

impl Inventory {
    pub(crate) fn volume(&self, name: &str) -> Option<&bollard::models::Volume> { self.volumes.iter().find(|volume| volume.name == name) }

    pub(crate) fn sharing(&self, name: &str, paths: &[PathBuf]) -> impl Iterator<Item = &bollard::models::Volume> {
        self.volumes.iter().filter(move |volume| volume.name != name && device(volume).is_some_and(|source| overlaps(paths, source)))
    }
}

// --- [RECONCILIATION]

pub(crate) fn change<M>(volume: &Volume<M>, runtime: Address) -> DesiredChange {
    let filesystem = volume.disk().map(|disk| Address::from(disk).child(Segment::Filesystem));
    let Volume { id, storage, access, size, owner, mode, .. } = volume;
    let runtime = volume.shared_filesystem().is_none().then_some(runtime);
    let on = runtime.as_ref().and_then(|runtime| runtime.on_machine().0.and_then(|name| Id::try_from(name.clone()).ok()).map(ComputeTarget::Machine).or_else(|| ComputeTarget::try_from(runtime).ok()));
    let size = size.filter(|_| matches!(on, Some(ComputeTarget::Cluster(_))));
    let work = work::storage::Volume { on, storage: storage.clone(), access: *access, size, owner: owner.clone(), mode: *mode };
    DesiredChange::new(id.into(), DesiredAction::Recorded, work.into()).needing(runtime.into_iter().chain(filesystem))
}

pub(crate) fn unsupported<M>(volume: &Volume<M>) -> Option<DeploymentError> { permissions::declared(volume).err() }

pub(crate) fn standing<'volume, M: Clone>(volumes: &Volumes, volume: &'volume Volume<M>) -> Cow<'volume, Volume<M>> {
    match volumes.named.get(&volume.id).map(|recorded| &recorded.storage) {
        Some(NamedStorage::Shared { filesystem, mounts: Mounts::Versions { .. }, .. })
            if matches!(volume.access, Access::Versions(_)) && volume.shared_filesystem().is_some_and(|declared| declared != filesystem) =>
            Cow::Owned(Volume { storage: Some(Storage::Filesystem(filesystem.clone())), ..volume.clone() }),
        _ => Cow::Borrowed(volume),
    }
}

pub(crate) fn require_in_place<M: Clone>(volumes: &Volumes, volume: &Volume<M>, target: Option<ComputeTarget>) -> Result<(), RecordError> {
    let volume = &*standing(volumes, volume);
    let targets = target.into_iter().collect::<BTreeSet<_>>();
    let is_elsewhere = |storage: &NamedStorage| !storage.matches(volume.storage.as_ref()) || volume.storage.is_none() && storage.targets() != targets;
    let moved = volumes.named.get_key_value(&volume.id).filter(|(_, recorded)| is_elsewhere(&recorded.storage)).map(VolumeEntry::from);
    RecordError::retained(moved.map(|recorded| format!("volume {} holds {recorded}. Moving it to other storage requires a volume transfer", recorded.name())))
}

pub(crate) async fn ensure<M: Clone>(claim: &Claim, project: &Project, docker: &Docker, observed: &Observation, volume: &Volume<M>, host: Host<'_>, request: Uuid) -> Result<(), DeploymentError> {
    let state = claim.state();
    let owner = Address::from(&volume.id);
    unsupported(volume).map_or(Ok(()), Err)?;
    require_in_place(&state.volumes, volume, host.name.cloned().map(ComputeTarget::from))?;
    let mounted = volume.disk().zip(host.name).map(|(disk, on)| filesystems::mounted(&state, &disk.into(), on.name())).transpose()?;
    let declaration = Declaration { state: &state, project, docker, observed, volume, request };
    let opened = declaration.open(host, mounted.as_ref().map(|(object, mount)| (object, mount))).await.map_err(|error| error.at(owner.clone()))?;
    record(claim, &volume.id, opened).await
}

async fn record(claim: &Claim, id: &Id<{ Kind::Volume }>, opened: NamedVolume) -> Result<(), DeploymentError> {
    let owner = Address::from(id);
    let archive = opened.archive.clone().filter(|archive| **archive != owner);
    claim
        .update(|next| {
            let rival = next.archive_owners.iter().find(|(other, original)| **other != owner && archive.as_ref() == Some(*original));
            RecordError::retained(rival.map(|(other, original)| format!("{other} already holds the archives of {original}")))?;
            next.archive_owners.remove(&owner);
            next.archive_owners.extend(archive.map(|original| (owner, original)));
            next.volumes.named.insert(id.clone(), opened);
            Ok(())
        })
        .await
}
