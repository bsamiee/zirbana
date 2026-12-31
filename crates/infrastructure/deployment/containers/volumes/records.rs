use std::collections::BTreeMap;
use std::path::PathBuf;

use bollard::models::Volume;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, FormerAddress, Id, Kind};
use zirbana::volume::Storage;
use zirbana_accounts::ObjectReference;
use zirbana_docker::{Docker, Project, ProjectClient};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_volumes::VolumeRefusal;
use zirbana_volumes::mounts::Mount;

use super::matches;
use super::shared::{disconnect, link};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::paths::{EngineHome, Location};
use crate::machines::bootstrap::while_locked;
use crate::state::Snapshot;
use crate::state::volumes::{Place, StoredVolume, VolumeEntry, VolumeKey, created};
use crate::state::work::storage::MountedDisk;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DIRECTORIES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Directory {
    pub(crate) owner: Address,
    pub(crate) mount: Mount,
    pub(crate) id: Uuid,
}

impl Directory {
    pub(crate) fn path(&self) -> PathBuf { self.mount.directory(self.id) }

    pub(crate) async fn open<C: zirbana_volumes::Kind>(&self, machine: &Machine) -> Result<zirbana_volumes::Volume<C>, DeploymentError> {
        let lost = || refused(&self.owner, format!("has lost its directory `{}`", self.path().display()));
        self.mount.volume(machine, self.id).await?.ok_or_else(lost)
    }
}

// --- [RECEIPTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Origin {
    Docker { created: Timestamp },
    Disk { disk: ObjectReference, filesystem: Option<Uuid> },
    Shared,
}

impl Origin {
    pub fn disk(disk: &ObjectReference, mount: &Mount) -> Self {
        Self::Disk { disk: ObjectReference { owner: None, ..disk.clone() }, filesystem: mount.source.try_as_device_ref().map(|filesystem| filesystem.uuid) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub(super) volume: String,
    pub(super) owner: Id<{ Kind::Volume }>,
    pub(super) archive: Option<FormerAddress>,
    pub(super) origin: Origin,
}

impl Receipt {
    fn path(volume: &str, home: EngineHome<'_>) -> PathBuf { home.path(Location::Volumes).join(volume) }

    pub(super) async fn read_all(machine: &Machine, home: EngineHome<'_>, volumes: impl IntoIterator<Item = &Volume>) -> Result<Vec<Self>, DeploymentError> {
        let volumes = volumes.into_iter().map(|volume| (Self::path(&volume.name, home), volume)).collect::<BTreeMap<_, _>>();
        let files = machine.with_privilege(home.scope().into()).contents::<Vec<u8>>(volumes.keys()).await?;
        let receipts = files.into_iter().map(|(path, bytes)| {
            let receipt: Self = zirbana::decoding::read(&bytes)?;
            let is_made = |volume: &&Volume| receipt.volume == volume.name && created(volume).is_some_and(|created| receipt.origin == Origin::Docker { created });
            volumes.get(&path).is_some_and(is_made).ok_or_else(|| refused(&(&receipt.owner).into(), format!("Docker volume {} no longer matches its machine record", receipt.volume)))?;
            Ok(receipt)
        });
        receipts.collect()
    }

    pub(super) async fn save(&self, machine: &Machine, home: EngineHome<'_>) -> Result<(), DeploymentError> {
        machine.with_privilege(home.scope().into()).place([(Self::path(&self.volume, home), Content::file(serde_json::to_vec(self)?, 0o600))]).await?;
        Ok(())
    }
}

// --- [RECORDS]

#[derive(Serialize, Deserialize)]
pub(crate) struct RecordedVolume {
    key: VolumeKey,
    stored: StoredVolume,
    receipt: Option<Receipt>,
    directory: Option<Directory>,
}

impl RecordedVolume {
    pub(crate) fn of(state: &Snapshot, volume: VolumeEntry<'_>, attached: Option<&Name>) -> Result<Self, DeploymentError> {
        let (owner, VolumeEntry { key, stored }) = (volume.owner(), volume);
        let (origin, directory) = match &stored.place {
            Place::Docker { created } => (created.map(|created| Origin::Docker { created }), None),
            Place::Claim { .. } => return Err(refused(&owner, format!("is in {}, where no Docker volume holds it", stored.on.iter().format(", ")))),
            Place::Directory { storage, id, .. } => {
                let unmounted = || refused(&owner, format!("is on {storage}, which no machine of this volume has mounted. A whole `apply` mounts it"));
                let on = attached.or_else(|| volume.machines().find(|on| state.reaches(stored, on))).ok_or_else(unmounted)?;
                let (origin, mount) = state.mounted(storage, on)?;
                (Some(origin), Some(Directory { owner: owner.clone(), mount: mount.clone(), id: *id }))
            }
        };
        let receipt = volume.id().zip(origin).map(|(id, origin)| Receipt { volume: stored.volume.clone(), owner: id.clone(), archive: stored.archive.clone(), origin });
        Ok(Self { key: key.clone(), stored: stored.clone(), receipt, directory })
    }

    pub(crate) const fn entry(&self) -> VolumeEntry<'_> { VolumeEntry { key: &self.key, stored: &self.stored } }

    // --- [PATHS]

    pub(crate) fn on_disk(&self) -> Option<&Directory> { self.directory.as_ref().filter(|_| self.stored.disk().is_some()) }

    pub(crate) fn paths(&self) -> impl Iterator<Item = PathBuf> {
        let linked = self.directory.iter().filter(|_| self.stored.shared_filesystem().is_some());
        self.directory.iter().map(Directory::path).chain(linked.map(|directory| link(directory.id)))
    }

    pub(crate) fn mismatch(&self, project: &Project, observed: &Volume) -> Option<String> {
        let volume = self.entry();
        let is_recorded = volume.id().map_or_else(|| project.owns_volume(observed, None), |_| matches(project, observed, self.paths().last().as_deref()));
        volume.refusal(Some(observed)).or_else(|| (!is_recorded).then(|| format!("volume {} no longer has the owner or mount recorded for {volume}", volume.name())))
    }

    // --- [RECEIPTS]

    fn require_receipt(&self, stored: Option<&Receipt>, recorded: Option<&Receipt>) -> Result<(), DeploymentError> {
        (stored == recorded).ok_or_else(|| refused(&self.entry().owner(), format!("the receipt of volume {} differs from the one the deployment recorded", self.stored.volume)))
    }

    async fn require_docker_receipt(&self, docker: &Docker, home: EngineHome<'_>, volume: Option<&Volume>) -> Result<(), DeploymentError> {
        let Some(receipt) = &self.receipt else { return Ok(()) };
        self.require_receipt(Receipt::read_all(&docker.host().machine, home, volume).await?.first(), volume.map(|_| receipt))
    }

    pub(crate) async fn observe(&self, docker: &ProjectClient, home: EngineHome<'_>) -> Result<Option<Volume>, DeploymentError> {
        let owner = self.entry().owner();
        let observing = async {
            let volume = docker.volume(&self.stored.volume).await?;
            match &self.directory {
                None => self.require_docker_receipt(docker, home, volume.as_ref()).await?,
                Some(directory) => {
                    let record = directory.mount.records::<Receipt>(&docker.host().machine).await?.remove(&directory.id);
                    let refusal = record.as_ref().map_or(Some(VolumeRefusal::Vacant), |record| record.contents.as_ref().err().cloned());
                    refusal.map_or(Ok(()), |refusal| Err(refused(&owner, format!("cannot be read from `{}`: {refusal}", directory.path().display()))))?;
                    self.require_receipt(record.and_then(|record| record.owner).as_ref(), self.receipt.as_ref())?;
                }
            }
            volume.as_ref().and_then(|observed| self.mismatch(&docker.project, observed)).map_or(Ok(volume), |reason| Err(refused(&owner, reason)))
        };
        observing.await.map_err(|error: DeploymentError| error.at(owner.clone()))
    }

    // --- [REMOVAL]

    pub(crate) async fn require_removable(&self, docker: &Docker, volume: Option<&Volume>) -> Result<(), DeploymentError> {
        let reviewing = async {
            let Some(Directory { mount, id, .. }) = &self.directory else { return self.require_docker_receipt(docker, EngineHome::System, volume).await };
            let stored = mount.removable::<Receipt>(&docker.host().machine, *id).await?;
            self.require_receipt(stored.as_ref(), stored.as_ref().and(self.receipt.as_ref()))
        };
        reviewing.await.map_err(|error: DeploymentError| error.at(self.entry().owner()))
    }

    pub(crate) async fn remove(&self, docker: &Docker, volume: Option<&Volume>, unregister: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let machine = &docker.host().machine;
        if let Some(Directory { mount, id, .. }) = self.on_disk() {
            let admit = async |stored: Option<Receipt>| {
                self.require_receipt(stored.as_ref(), stored.as_ref().and(self.receipt.as_ref()))?;
                unregister().await
            };
            return mount.remove(machine, *id, admit).await;
        }
        let unregistering = async {
            self.require_removable(docker, volume).await?;
            unregister().await
        };
        match (&self.directory, &self.receipt) {
            (Some(directory), _) => {
                unregistering.await?;
                disconnect(machine, [directory.id]).await
            }
            (None, Some(receipt)) => {
                let removing = async {
                    unregistering.await?;
                    Ok(machine.root().place([(Receipt::path(&receipt.volume, EngineHome::System), Content::Absent)]).await.map(drop)?)
                };
                while_locked(machine, EngineHome::System, removing).await
            }
            (None, None) => unregistering.await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn mounted(&self, storage: &Storage, on: &Name) -> Result<(Origin, &Mount), DeploymentError> {
        match storage {
            Storage::Disk(disk) => self.mounted_disk(&disk.into(), Some(on)).map(|(object, MountedDisk { mount, .. })| (Origin::disk(object, mount), mount)),
            Storage::Filesystem(filesystem) => self.shared_mount(filesystem, on).map(|mount| (Origin::Shared, mount)),
        }
    }

    pub(crate) fn directory(&self, volume: VolumeEntry<'_>, on: &Name) -> Option<Result<Directory, DeploymentError>> {
        let (storage, id) = volume.directory()?;
        Some(self.mounted(storage, on).map(|(_, mount)| Directory { owner: volume.owner(), mount: mount.clone(), id }))
    }

    pub(crate) fn reaches(&self, volume: &StoredVolume, on: &Name) -> bool { volume.shared_filesystem().is_none_or(|filesystem| self.is_mounted(filesystem, on)) }
}
