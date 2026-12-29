use core::iter::once;
use core::slice;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use bollard::models::{Mount, MountType, MountVolumeOptions};
use serde::Serialize;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::volume::{MountPath, Volume};
use zirbana_accounts::{ObjectReference, Owner};
use zirbana_docker::{Docker, Label, Project, projects::Observation};
use zirbana_machine::Machine;
use zirbana_machine::mounts::{self, Directories};

use self::records::{CATALOG, Filesystem, Receipt};
use self::selection::Selection;
use crate::changes::{DesiredAction, DesiredChange, resource_settings};
use crate::errors::refused;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::while_locked;
use crate::machines::removal::Inventory;
use crate::machines::storage::filesystems;
use crate::state::record::{MountPoint, Replica, Retained, VolumeStorage, Volumes, created};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod records;
mod selection;

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "v";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Host<'host> {
    pub name: Option<&'host Name>,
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
    pub async fn open(&self, Host { machine, home, .. }: Host<'_>, mounted: Option<(&ObjectReference, &mounts::Mount)>) -> Result<Retained, DeploymentError> {
        match (&self.volume.disk, mounted) {
            (None, _) => while_locked(machine, home, self.open_on_machine(machine, home)).await,
            (Some(disk), None) => Err(self.refuse(format!("needs {disk}, which is not mounted"))),
            (Some(disk), Some((object, mount))) => {
                let filesystem = Filesystem::new(object, mount);
                let open = async |directories: &Directories<'_, Receipt<Filesystem>>| self.open_on_disk(disk, &filesystem, &mount.path, directories).await;
                mount.directories(machine, Path::new(CATALOG), open).await
            }
        }
    }

    fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&(&self.volume.id).into(), reason) }

    async fn open_on_machine(&self, machine: &Machine, home: EngineHome<'_>) -> Result<Retained, DeploymentError> {
        let receipts = Receipt::read_all(machine, home, &self.observed.volumes).await?;
        let selection = self.select(&receipts, None)?;
        let current = self.docker.volume(&selection.name).await?;
        RecordError::retained(selection.record.and_then(|(point, retained)| retained.refusal(point, current.as_ref())))?;
        selection.require_unchanged(self.project, current.as_ref(), None)?;
        let Selection { name, identity, .. } = selection;
        let volume = match current {
            Some(volume) => volume,
            None => self.docker.named_volume(self.project, name.clone(), &name, None).await?,
        };
        let created = created(&volume).ok_or_else(|| self.refuse("Docker supplied no creation time to identify this volume"))?;
        Receipt { volume: name, identity: identity.clone(), origin: created }.save(machine, home).await?;
        Ok(Retained { volume: volume.name, created: Some(created), storage: VolumeStorage::Machine(identity) })
    }

    async fn open_on_disk(&self, disk: &Id<{ Kind::Disk }>, filesystem: &Filesystem, root: &Path, directories: &Directories<'_, Receipt<Filesystem>>) -> Result<Retained, DeploymentError> {
        let receipts = directories.owners();
        receipts.values().all(|receipt| receipt.origin == *filesystem).ok_or_else(|| self.refuse("the disk or filesystem differs from the one in its volume catalog"))?;
        let selection = self.select(receipts.values(), Some(root))?;
        let Selection { name, identity, .. } = &selection;
        let directory = directory(self.project, name).filter(|directory| receipts.get::<str>(directory.as_ref()) == selection.receipt);
        let directory = directory.ok_or_else(|| self.refuse(format!("volume {name} and the catalog of its disk disagree about its directory")))?;
        let path = root.join(directory.as_ref());
        let paths = slice::from_ref(&path);
        let inventory = Inventory::read(self.docker).await?;
        RecordError::retained(inventory.sharing(name, paths).map(|volume| format!("Docker volume {} also mounts the directory of {}", volume.name, self.volume.id)))?;
        let current = inventory.volume(name);
        selection.require_unchanged(self.project, current, Some(&path))?;
        let receipt = Receipt { volume: name.clone(), identity: identity.clone(), origin: filesystem.clone() };
        match selection {
            Selection { receipt: Some(_), .. } => directories.keep(directory.as_ref(), &receipt).await?,
            Selection { record: Some(_), .. } => return Err(self.refuse(format!("the catalog of the disk has no record of its directory {directory}"))),
            Selection { observed: Some(_), .. } => {
                let mut mounts = inventory.containers.iter().flat_map(|container| container.mounts.iter().flatten());
                let is_mounted = mounts.any(|mount| mount.name.as_ref() != Some(name) && mount.source.as_ref().is_some_and(|source| overlaps(paths, Path::new(source))));
                (!is_mounted).ok_or_else(|| self.refuse("a container also mounts the unregistered disk directory"))?;
                directories.keep(directory.as_ref(), &receipt).await?
            }
            Selection { .. } => {
                let orphan = directories.untracked().filter_map(OsStr::to_str).find(|entry| Owner::named(DIRECTORY, entry).is_some());
                orphan.map_or(Ok(()), |entry| Err(self.refuse(format!("disk directory {entry} has no owner. Restore its record or Docker mount before creating a volume"))))?;
                directories.create(directory.as_ref(), &receipt).await?
            }
        };
        let volume = match current {
            Some(volume) => volume.clone(),
            None => self.docker.named_volume(self.project, name.clone(), name, Some(&path)).await?,
        };
        let created = created(&volume);
        Ok(Retained { volume: volume.name, created, storage: VolumeStorage::Disk { identity: identity.clone(), disk: disk.clone(), directory } })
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
    volumes.of(&id.into()).next().map_or_else(|| available(&prefix(project), id.name(), volumes, &[]), |(_, retained)| retained.volume.clone())
}

fn available(prefix: &str, name: &Name, recorded: &Volumes, observed: &[bollard::models::Volume]) -> String {
    let volumes = recorded.0.values().map(|retained| &retained.volume).chain(observed.iter().map(|volume| &volume.name));
    let allocations = volumes.filter_map(|volume| allocation(prefix, volume)).filter(|(allocated, _)| *allocated == name.as_ref());
    let numbers = allocations.filter_map(|(_, number)| number.parse::<usize>().ok()).collect::<BTreeSet<_>>();
    match (0..).zip(numbers).take_while(|(next, number)| next == number).count() {
        0 => format!("{prefix}{name}"),
        next => format!("{prefix}{name}.{next}"),
    }
}

fn directory(project: &Project, volume: &str) -> Option<Name> {
    let (_, request) = allocation(&prefix(project), volume)?;
    Name::try_new(Owner::name(DIRECTORY, request.parse().ok()?)).ok()
}

fn matches(project: &Project, volume: &bollard::models::Volume, path: Option<&Path>) -> bool {
    let label = |key| project.namespace.value(Some(&volume.labels), key);
    let is_allocated = path.map(Path::file_name) == directory(project, &volume.name).as_ref().map(|directory| Some(OsStr::new(directory.as_ref())));
    is_allocated && label(Label::Name) == Some(volume.name.as_str()) && label(Label::Folder) == project.folder.as_deref() && project.owns_volume(volume, path)
}

// --- [MOUNTS]

pub(crate) fn mounts(project: &Project, volumes: &Volumes, paths: &BTreeMap<MountPath, Id<{ Kind::Volume }>>) -> Vec<Mount> {
    paths.iter().map(|(target, volume)| mounted(name(project, volumes, volume), target.to_string())).collect()
}

pub(crate) fn mounted(source: String, target: String) -> Mount {
    let options = MountVolumeOptions { no_copy: Some(true), ..MountVolumeOptions::default() };
    Mount { typ: Some(MountType::VOLUME), source: Some(source), target: Some(target), volume_options: Some(options), ..Mount::default() }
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

pub(crate) fn change<M: Serialize>(volume: &Volume<M>, runtime: Address) -> Result<DesiredChange, serde_json::Error> {
    let filesystem = volume.disk.as_ref().map(|disk| Address::from(disk).child(Segment::Filesystem));
    Ok(DesiredChange::new((&volume.id).into(), DesiredAction::Recorded, resource_settings(volume, &["id", "aliases", "protect"])?).needing(once(runtime).chain(filesystem)))
}

pub(crate) fn require_in_place<M>(volumes: &Volumes, volume: &Volume<M>, machine: Option<&Name>) -> Result<(), DeploymentError> {
    let is_moved = |(point, retained): &(&MountPoint, &Retained)| retained.disk() != volume.disk.as_ref() || volume.disk.is_none() && point.replica.machine.as_ref() != machine;
    let moved = volumes.named(&(&volume.id).into())?.filter(is_moved);
    Ok(RecordError::retained(moved.map(|(point, retained)| format!("volume {} holds {point}. Moving it to other storage requires a volume transfer", retained.volume)))?)
}

pub(crate) async fn ensure<M>(claim: &Claim, project: &Project, docker: &Docker, observed: &Observation, volume: &Volume<M>, host: Host<'_>, request: Uuid) -> Result<(), DeploymentError> {
    let state = claim.state();
    let owner = Address::from(&volume.id);
    require_in_place(&state.volumes, volume, host.name)?;
    let mounted = volume.disk.as_ref().map(|disk| filesystems::mounted(&state, &disk.into(), host.name)).transpose()?;
    let declaration = Declaration { state: &state, project, docker, observed, volume, request };
    let retained = declaration.open(host, mounted.as_ref().map(|(object, mount)| (object, mount))).await.map_err(|error| error.at(owner.clone()))?;
    let archive = retained.identity().and_then(|identity| identity.archive.as_ref()).map(Address::from).filter(|archive| *archive != owner);
    let point = MountPoint { replica: Replica { owner, machine: host.name.cloned(), number: None }, path: "/".into() };
    claim
        .update(|next| {
            let current = &point.replica.owner;
            next.volumes.require_exclusive(current, &retained.volume, &retained.storage)?;
            let rival = next.archive_owners.iter().find(|(other, original)| *other != current && archive.as_ref() == Some(*original));
            RecordError::retained(rival.map(|(other, original)| format!("{other} already holds the archives of {original}")))?;
            next.archive_owners.remove(current);
            next.archive_owners.extend(archive.map(|original| (current.clone(), original)));
            next.volumes.0.retain(|recorded, _| recorded.replica.owner != *current);
            next.volumes.0.insert(point, retained);
            Ok(())
        })
        .await
}
