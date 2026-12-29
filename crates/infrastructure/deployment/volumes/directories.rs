use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};

use futures::future::{OptionFuture, join};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::volume::Volume;
use zirbana_accounts::{Identity, NativeScope, Owner, Recorded};
use zirbana_docker::{Docker, Host, Project, projects::Observation};
use zirbana_machine::Machine;
use zirbana_machine::mounts::{DirectoryChange, Mount};

use super::{Selection, Storage};
use crate::errors::both;
use crate::record::{Backing, MountedDisk, Retained};
use crate::state::Snapshot;
use crate::storage::{filesystems::volume_mount, refused};
use crate::{DeploymentError, RecordError, ownership};

// --- [VALUES] --------------------------------------------------------------------------

const CATALOG: &str = ".volumes";
pub(super) const DIRECTORY: &str = "v";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CATALOG]

#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct Filesystem {
    scope: NativeScope,
    account: Option<String>,
    disk: Identity,
    uuid: Uuid,
}

impl Filesystem {
    fn recorded(address: &Address, disk: &Recorded, mount: &Mount) -> Result<Self, DeploymentError> {
        let scope = disk.scope.as_ref().ok_or_else(|| refused(address, "the mounted disk has no recorded provider identity"))?;
        Ok(Self { scope: scope.clone(), account: disk.account.clone(), disk: disk.identity.clone(), uuid: mount.uuid })
    }
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct Receipt {
    filesystem: Filesystem,
    project: Uuid,
    owner: Id<{ Kind::Volume }>,
    original: Option<Id<{ Kind::Volume }>>,
    native: String,
    directory: Name,
}

impl Receipt {
    fn archive(&self) -> &Id<{ Kind::Volume }> { self.original.as_ref().unwrap_or(&self.owner) }
}

struct Catalog<'disk> {
    entries: &'disk BTreeMap<String, Receipt>,
    project: Uuid,
}

impl<'disk> Catalog<'disk> {
    fn open(entries: &'disk BTreeMap<String, Receipt>, filesystem: &Filesystem, project: Uuid, owner: &Address) -> Result<Self, DeploymentError> {
        entries
            .iter()
            .all(|(name, held)| &held.filesystem == filesystem && name.as_str() == held.directory.as_ref())
            .ok_or_else(|| refused(owner, "the recorded directory, disk or filesystem differs from its catalog"))?;
        Ok(Self { entries, project })
    }

    fn find(&self, owner: &Address, aliases: &[Address], previous: Option<&Backing>) -> Result<Option<&'disk Receipt>, DeploymentError> {
        let names = core::iter::once(owner).chain(aliases).filter_map(|address| match address.segments() {
            [Segment::Volume(name)] => Some(name),
            _ => None,
        });
        let candidates = self.entries.values().filter(|held| held.project == self.project).filter(|held| {
            let pending = previous.is_some_and(|known| held.owner == known.owner && held.directory == known.directory);
            pending || names.clone().any(|name| name == held.owner.name())
        });
        candidates.at_most_one().map_err(|_| refused(owner, "more than one directory belongs to this volume and its aliases"))
    }

    fn archive(&self, state: &Snapshot, owner: &Address, source: &Address, previous: Option<&Receipt>, prior: Option<&Backing>) -> Result<Option<Id<{ Kind::Volume }>>, DeploymentError> {
        let reserved = |archive: &Address| {
            self.entries.values().any(|held| {
                held.project == self.project
                    && held.owner != *held.archive()
                    && previous.is_none_or(|selected| selected.directory != held.directory)
                    && matches!(archive.segments(), [Segment::Volume(name)] if name == held.archive().name())
            }) || state.archive_owners.iter().any(|(current, held)| current != owner && held == archive)
        };
        let archive = match (previous, reserved(source)) {
            (Some(held), true) if held.owner != *held.archive() => return Err(refused(owner, format!("another volume already claims the archives of {source}"))),
            (_, true) | (Some(Receipt { original: None, .. }), _) => (source != owner && !reserved(owner)).then_some(owner),
            (_, false) => Some(source),
        };
        let original = archive.map(TryInto::try_into).transpose()?;
        let agrees = prior.is_none_or(|backing| backing.archive == original || backing.archive.is_none() && archive == Some(owner) && Address::from(&backing.owner) != *owner);
        (agrees && state.archive_owners.get(owner).is_none_or(|recorded| archive == Some(recorded)))
            .then_some(original)
            .ok_or_else(|| refused(owner, "the retained volume and the disk disagree about its original archive"))
    }

    fn exclusive(&self, owner: &Address, native: &str, directory: &Name, previous: Option<&Receipt>) -> Result<(), DeploymentError> {
        let conflict = self.entries.values().find(|held| previous.is_none_or(|selected| selected.directory != held.directory) && (held.directory == *directory || held.native == native));
        conflict.map_or(Ok(()), |other| Err(refused(owner, format!("directory {directory} or Docker volume {native} already belongs to {}", other.owner))))
    }
}

// --- [ACCESS]

#[derive(Serialize, Deserialize)]
pub(crate) struct Directory {
    mount: Mount,
    receipt: Receipt,
}

impl Directory {
    pub(crate) fn catalog_entry(&self) -> PathBuf { self.mount.path.join(CATALOG).join(self.receipt.directory.as_ref()) }

    pub(crate) async fn on_host(state: &Snapshot, project: &Project, docker: &Docker, owner: &Address, retained: &Retained) -> Result<Option<PathBuf>, DeploymentError> {
        let machine = || match docker.host() {
            Host::Ssh(client) => Ok(Machine::from(client.clone())),
            _ => Err(refused(owner, "its named volume needs the recorded machine")),
        };
        match (Self::recorded(state, project, owner, retained)?, &retained.local) {
            (Some(directory), None) => directory.read(&machine()?).await.map(Some),
            (None, _) if owner.kind() != Kind::Volume => Ok(None),
            (None, _) => super::local::review(&machine()?, project, owner, retained).await.map(|()| None),
            (Some(_), Some(_)) => Err(refused(owner, "a volume cannot be both machine-local and disk-backed")),
        }
    }

    pub(crate) fn recorded(state: &Snapshot, project: &Project, owner: &Address, retained: &Retained) -> Result<Option<Self>, DeploymentError> {
        let Some(backing) = &retained.backing else { return Ok(None) };
        let on = state.volumes.named(owner)?.and_then(|(point, _)| point.replica.machine.as_ref()).ok_or_else(|| refused(owner, "the volume has no recorded machine"))?;
        Self::mounted(state, project, volume_mount(state, &backing.disk, on)?, owner, retained).map(Some)
    }

    pub(crate) fn mounted(state: &Snapshot, project: &Project, (disk, mount): (Recorded, Mount), owner: &Address, retained: &Retained) -> Result<Self, DeploymentError> {
        let backing = retained.backing.as_ref().ok_or_else(|| refused(owner, "the volume has no recorded disk directory"))?;
        state
            .volumes
            .named(owner)?
            .is_some_and(|(_, held)| held == retained && Address::from(&backing.owner) == *owner)
            .ok_or_else(|| refused(owner, "the recorded disk directory belongs to another volume"))?;
        state.volumes.require_exclusive(owner, &retained.volume, Some(backing))?;
        super::directory_matches(project, &retained.volume, Path::new(backing.directory.as_ref())).ok_or_else(|| refused(owner, "the Docker name identifies a different disk directory"))?;
        let original = backing.archive.as_ref().map(Address::from);
        (state.archive_owners.get(owner) == original.as_ref().filter(|&source| source != owner))
            .ok_or_else(|| refused(owner, "the recorded directory and the volume disagree about its original archive"))?;
        let receipt = Receipt {
            filesystem: Filesystem::recorded(&(&backing.disk).into(), &disk, &mount)?,
            project: ownership::owner(project),
            owner: backing.owner.clone(),
            original: backing.archive.clone(),
            native: retained.volume.clone(),
            directory: backing.directory.clone(),
        };
        Ok(Self { mount, receipt })
    }

    pub(crate) async fn read(&self, machine: &Machine) -> Result<PathBuf, DeploymentError> {
        self.access(machine, async |name| Ok((self.mount.path.join(&name), DirectoryChange::Read { name }))).await
    }

    pub(crate) async fn preview_removal(&self, machine: &Machine) -> Result<PathBuf, DeploymentError> {
        self.access(machine, async |name| Ok((self.mount.path.join(&name), DirectoryChange::PreviewRemoval { name }))).await
    }

    pub(crate) async fn remove(&self, machine: &Machine, admit: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        self.access(machine, async |name| {
            admit().await?;
            Ok(((), DirectoryChange::Remove { name }))
        })
        .await
    }

    async fn access<R>(&self, machine: &Machine, change: impl AsyncFnOnce(String) -> Result<(R, DirectoryChange<Receipt>), DeploymentError>) -> Result<R, DeploymentError> {
        let expected = &self.receipt;
        let owner = &Address::from(&expected.owner);
        (self.mount.uuid == expected.filesystem.uuid && self.mount.path.is_absolute()).ok_or_else(|| refused(owner, "the recorded mount differs from the volume's filesystem"))?;
        self.mount
            .directories(machine, Path::new(CATALOG), async |entries, _| {
                let catalog = Catalog::open(entries, &expected.filesystem, expected.project, owner)?;
                let found = catalog.find(owner, &[], None)?;
                found.is_none_or(|held| held == expected).ok_or_else(|| refused(owner, "the directory on disk differs from the retained volume"))?;
                catalog.exclusive(owner, &expected.native, &expected.directory, found)?;
                change(expected.directory.to_string()).await
            })
            .await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn overlaps(path: &Path, source: &str) -> bool {
    let source = Path::new(source);
    source.is_absolute() && (path.starts_with(source) || source.starts_with(path) || source.components().any(|part| part == Component::ParentDir))
}

impl MountedDisk<'_> {
    pub async fn open_volume<M>(&self, state: &Snapshot, project: &Project, docker: &Docker, inventory: &Observation, volume: &Volume<M>, request: Uuid) -> Result<Retained, DeploymentError> {
        let owner = Address::from(&volume.id);
        let disk = volume.disk.as_ref().ok_or_else(|| refused(&owner, "the volume declares no backing disk"))?;
        let filesystem = Filesystem::recorded(&disk.into(), self.disk, self.mount)?;
        let prior = state.volumes.named(&owner)?.map(|(_, held)| held);
        let moved = prior.is_some_and(|held| held.backing.as_ref().map(|known| &known.disk) != Some(disk));
        RecordError::retained(moved.then(|| format!("moving {owner} to other storage requires a volume transfer")))?;
        let (native, standing, directory) = self
            .mount
            .directories(self.machine, Path::new(CATALOG), async |entries, untracked| {
                let catalog = Catalog::open(entries, &filesystem, ownership::owner(project), &owner)?;
                let recorded = prior.and_then(|held| held.backing.as_ref());
                let found = catalog.find(&owner, &volume.options.aliases, recorded)?;
                let Selection { original, native, observed } = match (found, prior) {
                    (Some(held), _) => Selection { original: Address::from(held.archive()), native: held.native.clone(), observed: None },
                    (None, Some(_)) => return Err(refused(&owner, "the retained directory has no matching owner on disk")),
                    (None, None) => {
                        let reserved = entries.values().map(|held| held.native.as_str()).collect();
                        super::discover(project, inventory, state, volume, &Storage::Disk { reserved: &reserved, root: &self.mount.path, request })?
                    }
                };
                let archive = catalog.archive(state, &owner, &original, found, recorded)?;
                let existing = match (found, observed) {
                    (Some(held), _) => Some(held.directory.clone()),
                    (None, Some(held)) => {
                        let device = held.options.get("device").and_then(|path| Path::new(path).file_name()?.to_str());
                        Some(Name::try_new(device.ok_or_else(|| refused(&owner, "the Docker volume has no disk directory"))?)?)
                    }
                    (None, None) => None,
                };
                let fresh = || {
                    let orphan = untracked.iter().filter_map(|name| name.to_str()).find(|name| Owner::named(DIRECTORY, name).is_some());
                    match orphan {
                        Some(name) => Err(refused(&owner, format!("disk directory {name} has no owner. Restore its record or Docker mount before creating a volume"))),
                        None => Ok(Name::try_new(Owner::name(DIRECTORY, request))?),
                    }
                };
                let enrolled = existing.as_ref().map(ToString::to_string);
                let directory = existing.map_or_else(fresh, Ok)?;
                let path = self.mount.path.join(directory.as_ref());
                super::directory_matches(project, &native, &path).ok_or_else(|| refused(&owner, "the Docker name identifies a different disk directory"))?;
                let backing = Backing { disk: disk.clone(), directory, owner: volume.id.clone(), archive: archive.clone() };
                prior
                    .is_none_or(|held| held.volume == native && recorded.is_some_and(|previous| previous.same_directory(&backing)))
                    .ok_or_else(|| refused(&owner, "the retained volume and the disk disagree about its storage"))?;
                catalog.exclusive(&owner, &native, &backing.directory, found)?;
                state.volumes.require_exclusive(&owner, &native, Some(&backing))?;
                let adoption = observed.map(|_| docker.containers(HashMap::new()));
                let (volumes, users) = join(docker.volume_inventory(HashMap::new()), OptionFuture::from(adoption)).await;
                let ((volumes, complete), users) = both(volumes.map_err(DeploymentError::from), users.transpose().map_err(DeploymentError::from))?;
                complete.ok_or_else(|| refused(&owner, "Docker could not list all mounts sharing the disk"))?;
                let bound = users
                    .into_iter()
                    .flatten()
                    .flat_map(|container| container.mounts.into_iter().flatten())
                    .any(|mount| mount.name.as_deref() != Some(native.as_str()) && mount.source.as_deref().is_some_and(|source| overlaps(&path, source)));
                (!bound).ok_or_else(|| refused(&owner, "a container also mounts the unregistered disk directory"))?;
                let shared = volumes.iter().find(|held| held.name != native && held.options.get("device").is_some_and(|device| overlaps(&path, device)));
                RecordError::retained(shared.map(|held| format!("Docker volume {} also mounts the directory of {owner}", held.name)))?;
                let standing = volumes.into_iter().find(|held| held.name == native);
                found.is_none().then(|| super::unchanged(observed, standing.as_ref())).transpose()?;
                standing
                    .as_ref()
                    .is_none_or(|held| super::matches(project, &native, held, Some(&path)))
                    .ok_or_else(|| refused(&owner, format!("Docker volume {native} does not belong to this project and disk directory")))?;
                let record = Receipt { filesystem, project: catalog.project, owner: volume.id.clone(), original: archive, native: native.clone(), directory: backing.directory.clone() };
                let change = match enrolled {
                    Some(name) => DirectoryChange::Keep { name, record },
                    None => DirectoryChange::Create { name: backing.directory.to_string(), record },
                };
                Ok::<_, DeploymentError>(((native, standing, (backing, path)), change))
            })
            .await?;
        super::retain(project, docker, native, standing, Some(directory), &owner).await
    }
}
