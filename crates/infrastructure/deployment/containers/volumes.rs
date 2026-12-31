use core::fmt::Display;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use bollard::models::HostConfig;
use futures::future::OptionFuture;
use uuid::Uuid;
use zirbana::file::MountPath;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ResourceOptions, Segment};
use zirbana::volume::{Access, Storage, Volume};
use zirbana_docker::containers::temporary;
use zirbana_docker::{Docker, DockerError, Label, Project, ProjectClient, projects::Observation, volumes};
use zirbana_machine::{Machine, facts};
use zirbana_placement::candidates::{Assignment, Located};
use zirbana_provisioning::desired::Desired;
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::{Data, Dataset, Permissions};

use self::records::{Directory, Receipt};
use self::selection::Selection;
use crate::DeploymentError;
use crate::continuity::recovery;
use crate::errors::refused;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::while_locked;
use crate::machines::removal::Inventory;
use crate::state::volumes::{Layout, Place, StoredVolume, VolumeEntry, VolumeSource, Volumes, created};
use crate::state::work::Infrastructure;
use crate::state::{Claim, Snapshot, work};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod claims;
pub(crate) mod permissions;
pub(crate) mod records;
mod selection;
pub(crate) mod shared;
pub mod transfer;
pub(crate) mod users;
pub mod versions;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Declaration<'run, M> {
    pub docker: &'run ProjectClient,
    pub observed: &'run Observation,
    pub volume: &'run Volume<M>,
    pub request: Uuid,
    pub on: Option<&'run Id<{ Kind::Machine }>>,
    pub machine: &'run Machine,
    pub home: EngineHome<'run>,
}

impl<M> Declaration<'_, M> {
    pub(crate) async fn provide(&self, claim: &Claim) -> Result<(), DeploymentError>
    where M: Clone {
        let (state, owner) = (claim.state(), Address::from(&self.volume.id));
        require_in_place(&state.volumes, self.volume, self.on.cloned().map(ComputeTarget::from))?;
        let mounted = self.volume.storage.as_ref().zip(self.on).map(|(storage, on)| state.mounted(storage, on.name())).transpose()?;
        let opened = self.open(&state, mounted).await.map_err(|error| error.at(owner))?;
        claim.record_volume(&self.volume.id, opened).await
    }

    pub async fn open(&self, state: &Snapshot, mounted: Option<(Origin, &Mount)>) -> Result<StoredVolume, DeploymentError> {
        match (&self.volume.storage, self.on, mounted) {
            (None, ..) => while_locked(self.machine, self.home, self.open_in_docker(state)).await,
            (Some(storage), Some(on), Some((origin, mount))) => self.open_on(state, on, storage, mount, origin).await,
            (Some(storage), ..) => Err(self.refuse(format!("needs {storage}, which is not mounted"))),
        }
    }

    fn refuse(&self, reason: impl Display) -> DeploymentError { refused(&(&self.volume.id).into(), reason) }

    async fn open_in_docker(&self, state: &Snapshot) -> Result<StoredVolume, DeploymentError> {
        let Self { docker, observed, on, machine, home, .. } = *self;
        let permissions = permissions::due(state, self.volume)?;
        let receipts = Receipt::read_all(machine, home, &observed.volumes).await?;
        let selection = self.select(state, &receipts, None)?;
        let name = &selection.volume;
        let current = docker.volume(name).await?;
        DeploymentError::retained(selection.record.and_then(|recorded| recorded.refusal(current.as_ref())))?;
        selection.require_unchanged(&docker.project, current.as_ref(), None)?;
        let volume = match current {
            Some(volume) => volume,
            None => docker.ensure_volume(docker.project.volume(name.clone(), name, None)).await?,
        };
        let created = created(&volume).ok_or_else(|| self.refuse("Docker supplied no creation time to identify this volume"))?;
        OptionFuture::from(permissions.as_ref().map(|permissions| permissions::give(docker, volume.name.clone(), permissions))).await.transpose()?;
        let receipt = Receipt { volume: selection.volume, owner: self.volume.id.clone(), archive: selection.archive, origin: Origin::Docker { created } };
        receipt.save(machine, home).await?;
        let on = on.cloned().map(ComputeTarget::from).into_iter().collect();
        Ok(StoredVolume { archive: receipt.archive, on, ..StoredVolume::in_docker(volume.name, Some(created)) })
    }

    async fn open_on(&self, state: &Snapshot, on: &Id<{ Kind::Machine }>, storage: &Storage, mount: &Mount, origin: Origin) -> Result<StoredVolume, DeploymentError> {
        let is_shared = origin == Origin::Shared;
        let records = mount.records::<Receipt>(self.machine).await?;
        let receipts = || records.values().filter_map(|record| record.owner.as_ref());
        receipts().all(|receipt| receipt.origin == origin).ok_or_else(|| self.refuse("the disk or filesystem differs from the one its volumes were recorded on"))?;
        let selection = self.select(state, receipts(), Some(if is_shared { Path::new(shared::LINKS) } else { &mount.path }))?;
        let name = &selection.volume;
        let id = request(&self.docker.project, name).ok_or_else(|| self.refuse(format!("volume {name} has no name of a directory on its disk")))?;
        let recorded_there = records.get(&id).and_then(|record| record.owner.as_ref());
        (recorded_there == selection.written).ok_or_else(|| self.refuse(format!("volume {name} and the record of its directory {id} disagree")))?;
        let source = if is_shared { shared::link(id) } else { mount.directory(id) };
        self.require_exclusive(&selection, &source).await?;
        let unreadable = records.iter().find(|(_, record)| !is_shared && selection.written.is_none() && record.owner.is_none());
        unreadable.map_or(Ok(()), |(id, _)| Err(self.refuse(format!("disk directory {id} has no readable record of its owner. Repair that before creating a volume"))))?;
        let recorded = state.volumes.declared(&self.volume.id);
        let directory = &Directory { owner: (&self.volume.id).into(), mount: mount.clone(), id };
        let layout = match self.volume.access {
            Access::Versions(_) => {
                self.settle::<Dataset>(state, directory, &selection, origin).await?;
                Layout::Versions { published: recorded.and_then(StoredVolume::published) }
            }
            access @ (Access::SingleMachine | Access::Shared) => {
                let several = access == Access::Shared;
                let stays = several || recorded.is_none_or(|recorded| recorded.on.len() <= 1);
                stays.ok_or_else(|| self.refuse("is mounted on several machines. Place its programs on one of them before it takes `single-machine`"))?;
                let mut data = self.settle::<Data>(state, directory, &selection, origin).await?;
                let ended = data.contents.restorations.keys().copied().filter(|restore| !recovery::is_open(state, *restore)).collect::<Vec<_>>();
                for restore in ended {
                    data.discard(restore).await?;
                }
                Layout::Files { folder: data.contents.current, several }
            }
        };
        if !is_shared {
            self.docker.ensure_volume(self.docker.project.volume(name.clone(), name, Some(volumes::directory(&source)?))).await?;
        }
        let on = if is_shared { recorded.map_or_default(|recorded| recorded.on.clone()) } else { BTreeSet::from([on.clone().into()]) };
        Ok(StoredVolume { volume: name.clone(), archive: selection.archive.clone(), place: Place::Directory { storage: storage.clone(), id, layout }, on })
    }

    async fn settle<C: zirbana_volumes::Kind>(&self, state: &Snapshot, directory: &Directory, selection: &Selection<'_>, origin: Origin) -> Result<zirbana_volumes::Volume<C>, DeploymentError> {
        let Directory { mount, id, .. } = directory;
        let receipt = Receipt { volume: selection.volume.clone(), owner: self.volume.id.clone(), archive: selection.archive.clone(), origin };
        let permissions = permissions::due(state, self.volume)?;
        let mut volume = match selection {
            Selection { written: Some(_), .. } => mount.assign(self.machine, *id, &receipt).await?,
            Selection { written: None, record: None, observed: None, .. } => mount.create(self.machine, *id, permissions.as_ref().unwrap_or(&Permissions { .. }), &receipt).await?,
            Selection { written: None, .. } => return Err(self.refuse(format!("`{}` has no record of its owner, although volume {} is known", directory.path().display(), receipt.volume))),
        };
        if let Some(permissions) = &permissions {
            volume.permit(permissions).await?;
        }
        Ok(volume)
    }

    async fn require_exclusive(&self, selection: &Selection<'_>, source: &Path) -> Result<(), DeploymentError> {
        let Selection { record, written, observed, volume: name, .. } = selection;
        let (inventory, paths) = (Inventory::read(self.docker).await?, [source.to_owned()]);
        DeploymentError::retained(inventory.sharing(name, &paths).map(|volume| format!("Docker volume {} also mounts the directory of {}", volume.name, self.volume.id)))?;
        selection.require_unchanged(&self.docker.project, inventory.volume(name), Some(source))?;
        let mut mounts = inventory.containers.iter().flat_map(|container| container.mounts.iter().flatten());
        let is_unregistered = written.is_none() && record.is_none() && observed.is_some();
        let is_mounted = is_unregistered && mounts.any(|mount| mount.name.as_ref() != Some(name) && mount.source.as_ref().is_some_and(|source| overlaps(&paths, Path::new(source))));
        (!is_mounted).ok_or_else(|| self.refuse("a container also mounts the unregistered disk directory"))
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
    volumes.declared(id).map_or_else(|| available(&prefix(project), id.name(), volumes, &[]), |recorded| recorded.volume.clone())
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
    volumes.declared(id).map_or_else(|| VolumeSource::whole(name(project, volumes, id)), StoredVolume::source)
}

pub(crate) fn mounts(project: &Project, volumes: &Volumes, paths: &BTreeMap<MountPath, Id<{ Kind::Volume }>>) -> Vec<bollard::models::Mount> {
    paths.iter().map(|(target, volume)| source(project, volumes, volume).mount(target.to_string())).collect()
}

async fn holding(docker: &ProjectClient, mount: bollard::models::Mount) -> Result<temporary::Container, DockerError> {
    temporary::Container::with_curl(docker, HostConfig { mounts: Some(vec![mount]), network_mode: Some("none".to_owned()), ..HostConfig::default() }).await
}

pub(crate) async fn filesystem(docker: &Docker, volume: &bollard::models::Volume) -> Result<facts::storage::Filesystem, DeploymentError> {
    let path = device(volume).unwrap_or_else(|| Path::new(&volume.mountpoint));
    Ok(facts::storage::Filesystem::observe(&docker.host().machine.root(), path).await?)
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

pub(crate) fn change<M: Located + Clone>(volume: &Volume<M>) -> Desired<Infrastructure> {
    let on = if volume.shared_filesystem().is_some() { Assignment::default() } else { volume.on.places() };
    let declared = Volume { size: volume.size.filter(|_| on.clusters().next().is_some()), options: ResourceOptions::default(), on: (), ..volume.clone() };
    Desired::recorded((&volume.id).into(), work::storage::Volume { on, declared }.into()).needing(volume.disk().map(|disk| Address::from(disk).child(Segment::Filesystem)))
}

pub(crate) fn in_place<'volume, M: Clone>(volumes: &Volumes, volume: &'volume Volume<M>) -> Cow<'volume, Volume<M>> {
    let has_versions = |recorded: &&StoredVolume| matches!((recorded.layout(), volume.access), (Some(Layout::Versions { .. }), Access::Versions(_)));
    let current = volumes.declared(&volume.id).filter(has_versions).and_then(StoredVolume::storage).filter(|_| volume.shared_filesystem().is_some());
    current.map_or(Cow::Borrowed(volume), |current| Cow::Owned(Volume { storage: Some(current.clone()), ..volume.clone() }))
}

pub(crate) fn require_in_place<M: Clone>(volumes: &Volumes, volume: &Volume<M>, target: Option<ComputeTarget>) -> Result<(), DeploymentError> {
    let volume = &*in_place(volumes, volume);
    let targets = target.into_iter().collect::<BTreeSet<_>>();
    let is_elsewhere = |recorded: &VolumeEntry<'_>| recorded.storage() != volume.storage.as_ref() || volume.storage.is_none() && recorded.on != targets;
    let moved = volumes.at(&(&volume.id).into()).filter(is_elsewhere);
    DeploymentError::retained(moved.map(|recorded| format!("volume {} holds {recorded}. Moving it to other storage requires a volume transfer", recorded.name())))
}

impl Claim {
    async fn record_volume(&self, id: &Id<{ Kind::Volume }>, opened: StoredVolume) -> Result<(), DeploymentError> {
        let owner = Address::from(id);
        let archive = opened.archive.clone().filter(|archive| **archive != owner);
        let recording = self.try_update(|next| {
            let rival = next.archive_owners.iter().find(|(other, original)| **other != owner && archive.as_ref() == Some(*original));
            DeploymentError::retained(rival.map(|(other, original)| format!("{other} already holds the archives of {original}")))?;
            next.archive_owners.remove(&owner);
            next.archive_owners.extend(archive.map(|original| (owner, original)));
            next.volumes.stored.insert(id.clone().into(), opened);
            Ok(())
        });
        recording.await
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use records::Origin;
