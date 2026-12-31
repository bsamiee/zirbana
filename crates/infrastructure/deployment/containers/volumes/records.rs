use std::collections::BTreeMap;
use std::path::PathBuf;

use bollard::models::Volume;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{FormerAddress, Id, Kind};
use zirbana::volume::Storage;
use zirbana_accounts::{ObjectReference, Owner};
use zirbana_docker::{Docker, Project, ProjectClient};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_volumes::VolumeError;
use zirbana_volumes::catalog::{Catalog, Entry};
use zirbana_volumes::mounts::Mount;

use super::shared::{disconnect, link};
use super::{DIRECTORY, matches};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::paths::{EngineHome, Location};
use crate::machines::bootstrap::while_locked;
use crate::state::Snapshot;
use crate::state::volumes::{AnonymousVolume, MountPoint, NamedVolume, Place, VolumeEntry, created};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECEIPTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct VolumeIdentity {
    pub(super) owner: Id<{ Kind::Volume }>,
    pub(super) archive: Option<FormerAddress>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Origin {
    Docker { created: Timestamp },
    Disk { disk: ObjectReference, filesystem: Option<Uuid> },
    Shared,
}

impl Origin {
    pub(super) fn disk(disk: &ObjectReference, mount: &Mount) -> Self {
        Self::Disk { disk: ObjectReference { owner: None, ..disk.clone() }, filesystem: mount.source.try_as_device_ref().map(|filesystem| filesystem.uuid) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub(super) volume: String,
    pub(super) identity: VolumeIdentity,
    pub(super) origin: Origin,
}

impl Receipt {
    fn path(volume: &str, home: EngineHome<'_>) -> PathBuf { home.path(Location::Volumes).join(volume) }

    pub(super) async fn read_all(machine: &Machine, home: EngineHome<'_>, volumes: impl IntoIterator<Item = &Volume>) -> Result<Vec<Self>, DeploymentError> {
        let volumes = volumes.into_iter().map(|volume| (Self::path(&volume.name, home), volume)).collect::<BTreeMap<_, _>>();
        let files = machine.with_privilege(home.scope().into()).contents::<Vec<u8>>(volumes.keys().map(PathBuf::as_path)).await?;
        let receipts = files.into_iter().map(|(path, bytes)| {
            let receipt: Self = zirbana::decoding::read(&bytes)?;
            let is_made = |volume: &&Volume| receipt.volume == volume.name && created(volume).is_some_and(|created| receipt.origin == Origin::Docker { created });
            volumes.get(&path).is_some_and(is_made).ok_or_else(|| refused(&(&receipt.identity.owner).into(), format!("Docker volume {} no longer matches its machine record", receipt.volume)))?;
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
pub(crate) enum RecordedVolume {
    Anonymous(MountPoint, AnonymousVolume),
    Named { id: Id<{ Kind::Volume }>, volume: Box<NamedVolume>, receipt: Box<Receipt>, mount: Option<Mount> },
}

impl RecordedVolume {
    pub(crate) fn of(state: &Snapshot, volume: VolumeEntry<'_>) -> Result<Self, DeploymentError> { Self::on(state, volume, None) }

    pub(crate) fn on(state: &Snapshot, volume: VolumeEntry<'_>, attached: Option<&Name>) -> Result<Self, DeploymentError> {
        let (id, recorded) = match volume {
            VolumeEntry::Anonymous(point, recorded) => return Ok(Self::Anonymous(point.clone(), recorded.clone())),
            VolumeEntry::Named(id, recorded) => (id, recorded),
        };
        let (origin, mount) = match &recorded.place {
            Place::Docker { created } => (Origin::Docker { created: *created }, None),
            Place::Claim { .. } => return Err(refused(&id.into(), format!("is in {}, where no Docker volume holds it", recorded.on.iter().format(", ")))),
            Place::Directory { storage, .. } => {
                let current = volume.machines().find(|on| volume.shared_filesystem().is_none_or(|filesystem| state.is_mounted(filesystem, on)));
                let unmounted = || refused(&id.into(), format!("is on {storage}, which no machine of this volume has mounted. A whole `apply` mounts it"));
                let on = attached.or(current).ok_or_else(unmounted)?;
                match storage {
                    Storage::Disk(disk) => {
                        let (object, mount) = state.disk_mount(&disk.into(), on)?;
                        (Origin::disk(&object, &mount), Some(mount))
                    }
                    Storage::Filesystem(filesystem) => (Origin::Shared, Some(state.shared_mount(filesystem, on)?.clone())),
                }
            }
        };
        let receipt = Receipt { volume: recorded.volume.clone(), identity: VolumeIdentity { owner: id.clone(), archive: recorded.archive.clone() }, origin };
        Ok(Self::Named { id: id.clone(), volume: Box::new(recorded.clone()), receipt: Box::new(receipt), mount })
    }

    pub(crate) const fn entry(&self) -> VolumeEntry<'_> {
        match self {
            Self::Anonymous(point, recorded) => VolumeEntry::Anonymous(point, recorded),
            Self::Named { id, volume, .. } => VolumeEntry::Named(id, volume),
        }
    }

    // --- [PATHS]

    fn directory(&self) -> Option<(&Mount, Uuid)> { if let Self::Named { mount: Some(mount), .. } = self { Some((mount, self.entry().directory()?.1)) } else { None } }

    pub(crate) fn on_disk(&self) -> Option<(&Mount, Uuid)> { self.directory().filter(|_| self.entry().disk().is_some()) }

    fn link(&self) -> Option<PathBuf> { self.entry().shared().map(|(_, directory)| link(directory)) }

    pub(crate) fn paths(&self) -> impl Iterator<Item = PathBuf> { self.directory().map(|(mount, directory)| mount.directory(directory)).into_iter().chain(self.link()) }

    pub(crate) fn mismatch(&self, project: &Project, observed: &Volume) -> Option<String> {
        let volume = self.entry();
        let is_recorded = match self {
            Self::Anonymous(..) => project.owns_volume(observed, None),
            Self::Named { .. } => matches(project, observed, self.paths().last().as_deref()),
        };
        volume.refusal(Some(observed)).or_else(|| (!is_recorded).then(|| format!("volume {} no longer has the owner or mount recorded for {volume}", volume.name())))
    }

    // --- [RECEIPTS]

    fn require_receipt(&self, stored: Option<&Receipt>, recorded: Option<&Receipt>) -> Result<(), DeploymentError> {
        let volume = self.entry();
        (stored == recorded).ok_or_else(|| refused(&volume.owner(), format!("the receipt of volume {} differs from the one the deployment recorded", volume.name())))
    }

    async fn admitted(&self, receipt: &Receipt, catalog: Catalog<Receipt>, directory: Uuid) -> Result<Entry<Receipt>, DeploymentError> {
        let directory = Owner::name(DIRECTORY, directory);
        let stored = catalog.owner(&directory);
        self.require_receipt(stored, stored.map(|_| receipt))?;
        Ok(catalog.entry(directory).await?)
    }

    async fn review(&self, docker: &Docker, home: EngineHome<'_>, volume: Option<&Volume>, admits: impl AsyncFnOnce(Entry<Receipt>) -> Result<(), VolumeError>) -> Result<(), DeploymentError> {
        let Self::Named { receipt, .. } = self else { return Ok(()) };
        let machine = &docker.host().machine;
        let reviewed = match self.directory() {
            None => self.require_receipt(Receipt::read_all(machine, home, volume).await?.first(), volume.map(|_| &**receipt)),
            Some((mount, directory)) => mount.catalog(machine, async |catalog| Ok(admits(self.admitted(receipt, catalog, directory).await?).await?)).await,
        };
        reviewed.map_err(|error: DeploymentError| error.at(self.entry().owner()))
    }

    pub(crate) async fn observe(&self, docker: &ProjectClient, home: EngineHome<'_>) -> Result<Option<Volume>, DeploymentError> {
        let owner = self.entry().owner();
        let volume = docker.volume(self.entry().name()).await.map_err(|error| DeploymentError::from(error).at(owner.clone()))?;
        self.review(docker, home, volume.as_ref(), async |entry| entry.owned().map(drop)).await?;
        volume.as_ref().and_then(|observed| self.mismatch(&docker.project, observed)).map_or(Ok(volume), |reason| Err(refused(&owner, reason)))
    }

    // --- [REMOVAL]

    pub(crate) async fn require_removable(&self, docker: &Docker, volume: Option<&Volume>) -> Result<(), DeploymentError> {
        self.review(docker, EngineHome::System, volume, async |entry| entry.removal().await.map(drop)).await
    }

    pub(crate) async fn remove(&self, docker: &Docker, volume: Option<&Volume>, unregister: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let Self::Named { volume: recorded, receipt, .. } = self else { return unregister().await };
        let machine = &docker.host().machine;
        if let Some((mount, directory)) = self.on_disk() {
            let removing = async |catalog| {
                let removal = self.admitted(receipt, catalog, directory).await?.removal().await?;
                unregister().await?;
                Ok::<_, DeploymentError>(removal.run().await?)
            };
            return mount.catalog(machine, removing).await;
        }
        let unregistering = async {
            self.require_removable(docker, volume).await?;
            unregister().await
        };
        match recorded.shared() {
            Some((_, directory)) => {
                unregistering.await?;
                disconnect(machine, [directory]).await
            }
            None => {
                let removing = async {
                    unregistering.await?;
                    Ok(machine.root().place([(Receipt::path(&recorded.volume, EngineHome::System), Content::Absent)]).await.map(drop)?)
                };
                while_locked(machine, EngineHome::System, removing).await
            }
        }
    }
}
