use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bollard::models::Volume;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind};
use zirbana_accounts::ObjectReference;
use zirbana_docker::{Docker, Project};
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::Content;
use zirbana_machine::mounts::{Directories, Mount};
use zirbana_machine::{Machine, MachineError};

use super::matches;
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::machines::bootstrap::while_locked;
use crate::machines::storage::filesystems;
use crate::state::Snapshot;
use crate::state::record::{MountPoint, Replica, Retained, VolumeIdentity, VolumeStorage, created};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CATALOG: &str = ".volumes";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECEIPTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Filesystem {
    disk: ObjectReference,
    uuid: Uuid,
}

impl Filesystem {
    pub(super) fn new(disk: &ObjectReference, mount: &Mount) -> Self { Self { disk: ObjectReference { owner: None, ..disk.clone() }, uuid: mount.uuid } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Receipt<Origin> {
    pub(super) volume: String,
    pub(super) identity: VolumeIdentity,
    pub(super) origin: Origin,
}

impl Receipt<Timestamp> {
    fn path(volume: &str, home: EngineHome<'_>) -> PathBuf { home.path(Location::Directory(Directory::Volumes)).join(volume) }

    pub(super) async fn read_all(machine: &Machine, home: EngineHome<'_>, volumes: impl IntoIterator<Item = &Volume>) -> Result<Vec<Self>, DeploymentError> {
        let volumes = volumes.into_iter().map(|volume| (Self::path(&volume.name, home), volume)).collect::<BTreeMap<_, _>>();
        let files = machine.read_all(volumes.keys().map(PathBuf::as_path), home.scope().into()).await?;
        let receipts = files.into_iter().map(|(path, bytes)| {
            let receipt: Self = zirbana::decoding::read(&bytes)?;
            let is_current = volumes.get(&path).is_some_and(|volume| receipt.volume == volume.name && Some(receipt.origin) == created(volume));
            is_current.ok_or_else(|| refused(&(&receipt.identity.owner).into(), format!("Docker volume {} no longer matches its machine record", receipt.volume)))?;
            Ok(receipt)
        });
        receipts.collect()
    }

    pub(super) async fn save(&self, machine: &Machine, home: EngineHome<'_>) -> Result<(), DeploymentError> {
        machine.place([(Self::path(&self.volume, home), Content::file(serde_json::to_vec(self)?, 0o600))], home.scope().into()).await?;
        Ok(())
    }
}

// --- [RECORDS]

#[derive(Serialize, Deserialize)]
enum Backing {
    Anonymous,
    Machine(Receipt<Timestamp>),
    Disk { mount: Mount, directory: Name, receipt: Box<Receipt<Filesystem>> },
}

#[derive(Serialize, Deserialize)]
pub(crate) struct RecordedVolume {
    pub(crate) point: MountPoint,
    pub(crate) retained: Retained,
    backing: Backing,
}

impl RecordedVolume {
    pub(crate) fn of(state: &Snapshot, (point, retained): (&MountPoint, &Retained)) -> Result<Self, DeploymentError> {
        let Replica { owner, machine, .. } = &point.replica;
        state.volumes.require_exclusive(owner, &retained.volume, &retained.storage)?;
        let is_current = |identity: &VolumeIdentity| Address::from(&identity.owner) == *owner && state.volumes.of(owner).any(|(_, current)| current == retained);
        retained.identity().is_none_or(is_current).ok_or_else(|| refused(owner, "the recorded storage belongs to another volume"))?;
        let volume = retained.volume.clone();
        let backing = match &retained.storage {
            VolumeStorage::Anonymous if owner.kind() == Kind::Volume => return Err(refused(owner, "the deployment records no storage for this named volume")),
            VolumeStorage::Anonymous => Backing::Anonymous,
            VolumeStorage::Machine(identity) => {
                let origin = retained.created.ok_or_else(|| refused(owner, "the deployment records no creation time to identify this volume"))?;
                Backing::Machine(Receipt { volume, identity: identity.clone(), origin })
            }
            VolumeStorage::Disk { identity, disk, directory } => {
                let (object, mount) = filesystems::mounted(state, &disk.into(), machine.as_ref())?;
                let origin = Filesystem::new(&object, &mount);
                Backing::Disk { mount, directory: directory.clone(), receipt: Box::new(Receipt { volume, identity: identity.clone(), origin }) }
            }
        };
        Ok(Self { point: point.clone(), retained: retained.clone(), backing })
    }

    pub(crate) fn paths(&self) -> Vec<PathBuf> {
        match &self.backing {
            Backing::Anonymous | Backing::Machine(_) => Vec::new(),
            Backing::Disk { mount, directory, .. } => [&mount.path, &mount.path.join(CATALOG)].map(|folder| folder.join(directory.as_ref())).into(),
        }
    }

    pub(crate) fn mismatch(&self, project: &Project, observed: &Volume) -> Option<String> {
        let Self { point, retained, backing } = self;
        let is_recorded = match backing {
            Backing::Anonymous => project.owns_volume(observed, None),
            Backing::Machine(_) => matches(project, observed, None),
            Backing::Disk { mount, directory, .. } => matches(project, observed, Some(&mount.path.join(directory.as_ref()))),
        };
        retained.refusal(point, Some(observed)).or_else(|| (!is_recorded).then(|| format!("volume {} no longer has the owner or mount recorded for {point}", retained.volume)))
    }

    // --- [RECEIPTS]

    fn agrees<Origin: PartialEq>(&self, stored: Option<&Receipt<Origin>>, recorded: Option<&Receipt<Origin>>) -> Result<(), DeploymentError> {
        (stored == recorded).ok_or_else(|| refused(&self.point.replica.owner, format!("the receipt of volume {} differs from the one the deployment recorded", self.retained.volume)))
    }

    async fn review(&self, docker: &Docker, volume: Option<&Volume>, permit: impl FnOnce(&str, &Directories<'_, Receipt<Filesystem>>) -> Result<(), MachineError>) -> Result<(), DeploymentError> {
        let machine = &machine(docker);
        match &self.backing {
            Backing::Anonymous => Ok(()),
            Backing::Machine(receipt) => self.agrees(Receipt::read_all(machine, EngineHome::System, volume).await?.first(), volume.map(|_| receipt)),
            Backing::Disk { mount, directory, receipt } => {
                let review = async |directories: &Directories<'_, Receipt<Filesystem>>| {
                    let stored = directories.owners().get::<str>(directory.as_ref());
                    self.agrees(stored, stored.map(|_| &**receipt))?;
                    Ok::<_, DeploymentError>(permit(directory.as_ref(), directories)?)
                };
                mount.directories(machine, Path::new(CATALOG), review).await
            }
        }
    }

    pub(crate) async fn confirm(&self, docker: &Docker, volume: Option<&Volume>) -> Result<(), DeploymentError> {
        self.review(docker, volume, |name, directories| directories.path(name).map(drop)).await.map_err(|error| error.at(self.point.replica.owner.clone()))
    }

    pub(crate) async fn observe(&self, project: &Project, docker: &Docker) -> Result<Option<Volume>, DeploymentError> {
        let owner = &self.point.replica.owner;
        let volume = docker.volume(&self.retained.volume).await.map_err(|error| DeploymentError::from(error).at(owner.clone()))?;
        self.confirm(docker, volume.as_ref()).await?;
        volume.as_ref().and_then(|observed| self.mismatch(project, observed)).map_or(Ok(volume), |reason| Err(refused(owner, reason)))
    }

    // --- [REMOVAL]

    pub(crate) async fn require_removable(&self, docker: &Docker, volume: Option<&Volume>) -> Result<(), DeploymentError> {
        self.review(docker, volume, |name, directories| directories.require_removable(name)).await.map_err(|error| error.at(self.point.replica.owner.clone()))
    }

    pub(crate) async fn remove(&self, docker: &Docker, volume: Option<&Volume>, unregister: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let machine = &machine(docker);
        match &self.backing {
            Backing::Anonymous => unregister().await,
            Backing::Machine(receipt) => {
                let removing = async {
                    self.require_removable(docker, volume).await?;
                    unregister().await?;
                    machine.place([(Receipt::path(&receipt.volume, EngineHome::System), Content::Absent)], Privilege::Root).await?;
                    Ok::<_, DeploymentError>(())
                };
                while_locked(machine, EngineHome::System, removing).await
            }
            Backing::Disk { mount, directory, receipt } => {
                let remove = async |directories: &Directories<'_, Receipt<Filesystem>>| {
                    let stored = directories.owners().get::<str>(directory.as_ref());
                    self.agrees(stored, stored.map(|_| &**receipt))?;
                    directories.require_removable(directory.as_ref())?;
                    unregister().await?;
                    Ok::<_, DeploymentError>(directories.remove(directory.as_ref()).await?)
                };
                mount.directories(machine, Path::new(CATALOG), remove).await
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn machine(docker: &Docker) -> Machine {
    match docker.host() {
        zirbana_docker::Host::Ssh(client) => client.clone().into(),
        _ => Machine::Local,
    }
}
