use std::collections::BTreeMap;
use std::path::PathBuf;

use bollard::models::Volume;
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{FormerAddress, Id, Kind};
use zirbana_accounts::{ObjectReference, Owner};
use zirbana_docker::{Docker, Project};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_volumes::VolumeError;
use zirbana_volumes::catalog::{Catalog, Entry};
use zirbana_volumes::mounts::Mount;

use super::shared::{disconnect, link};
use super::{DIRECTORY, matches};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::machines::bootstrap::while_locked;
use crate::machines::filesystems::{mounted, stands};
use crate::machines::storage::filesystems;
use crate::state::Snapshot;
use crate::state::volumes::{AnonymousVolume, MountPoint, NamedStorage, NamedVolume, VolumeEntry, created};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECEIPTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct VolumeIdentity {
    pub(super) owner: Id<{ Kind::Volume }>,
    pub(super) archive: Option<FormerAddress>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Filesystem {
    disk: ObjectReference,
    uuid: Option<Uuid>,
}

impl Filesystem {
    pub(super) fn new(disk: &ObjectReference, mount: &Mount) -> Self {
        Self { disk: ObjectReference { owner: None, ..disk.clone() }, uuid: mount.source.try_as_device_ref().map(|filesystem| filesystem.uuid) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Receipt<Origin> {
    pub(super) volume: String,
    pub(super) identity: VolumeIdentity,
    pub(super) origin: Origin,
}

impl Receipt<Timestamp> {
    fn path(volume: &str, home: EngineHome<'_>) -> PathBuf { home.path(Location::Directory(Directory::Volumes)).join(volume) }

    pub(super) async fn read_all(machine: &Machine, home: EngineHome<'_>, volumes: impl IntoIterator<Item = &Volume>) -> Result<Vec<Self>, DeploymentError> {
        let volumes = volumes.into_iter().map(|volume| (Self::path(&volume.name, home), volume)).collect::<BTreeMap<_, _>>();
        let files = machine.with_privilege(home.scope().into()).contents::<Vec<u8>>(volumes.keys().map(PathBuf::as_path)).await?;
        let receipts = files.into_iter().map(|(path, bytes)| {
            let receipt: Self = zirbana::decoding::read(&bytes)?;
            let is_current = volumes.get(&path).is_some_and(|volume| receipt.volume == volume.name && Some(receipt.origin) == created(volume));
            is_current.ok_or_else(|| refused(&(&receipt.identity.owner).into(), format!("Docker volume {} no longer matches its machine record", receipt.volume)))?;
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
    Named(Id<{ Kind::Volume }>, Box<NamedVolume>, Registration),
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Registration {
    Machine(Receipt<Timestamp>),
    Disk { mount: Mount, directory: Uuid, receipt: Box<Receipt<Filesystem>> },
    Shared { mount: Mount, directory: Uuid, receipt: Box<Receipt<()>> },
}

#[derive(Clone, Copy)]
enum Demand {
    Owned,
    Removable,
}

impl Demand {
    async fn admit<Owner>(self, entry: Entry<Owner>) -> Result<(), VolumeError> {
        match self {
            Self::Owned => entry.owned().map(drop),
            Self::Removable => entry.removal().await.map(drop),
        }
    }
}

impl RecordedVolume {
    pub(crate) fn of(state: &Snapshot, volume: VolumeEntry<'_>) -> Result<Self, DeploymentError> { Self::on(state, volume, None) }

    pub(crate) fn on(state: &Snapshot, volume: VolumeEntry<'_>, attached: Option<&Name>) -> Result<Self, DeploymentError> {
        let (id, recorded) = match volume {
            VolumeEntry::Anonymous(point, recorded) => return Ok(Self::Anonymous(point.clone(), recorded.clone())),
            VolumeEntry::Named(id, recorded) => (id, recorded),
        };
        let (name, identity) = (recorded.volume.clone(), VolumeIdentity { owner: id.clone(), archive: recorded.archive.clone() });
        let registration = match &recorded.storage {
            NamedStorage::Machine { created, .. } => Registration::Machine(Receipt { volume: name, identity, origin: *created }),
            NamedStorage::Disk { disk, directory, machine, .. } => {
                let (object, mount) = filesystems::mounted(state, &disk.into(), attached.unwrap_or(machine.name()))?;
                let origin = Filesystem::new(&object, &mount);
                Registration::Disk { mount, directory: *directory, receipt: Box::new(Receipt { volume: name, identity, origin }) }
            }
            NamedStorage::Cluster { cluster, .. } => return Err(refused(&id.into(), format!("is in {cluster}, where no Docker volume holds it"))),
            NamedStorage::Shared { filesystem, directory, .. } => {
                let standing = volume.machines().find(|on| stands(state, filesystem, on));
                let on = attached.or(standing).ok_or_else(|| refused(&id.into(), format!("is on {filesystem}, which no machine of this volume has mounted. A whole `apply` mounts it")))?;
                Registration::Shared { mount: mounted(state, filesystem, on)?.clone(), directory: *directory, receipt: Box::new(Receipt { volume: name, identity, origin: () }) }
            }
        };
        Ok(Self::Named(id.clone(), Box::new(recorded.clone()), registration))
    }

    pub(crate) const fn entry(&self) -> VolumeEntry<'_> {
        match self {
            Self::Anonymous(point, recorded) => VolumeEntry::Anonymous(point, recorded),
            Self::Named(id, recorded, _) => VolumeEntry::Named(id, recorded),
        }
    }

    pub(crate) const fn on_disk(&self) -> Option<(&Mount, Uuid)> { if let Self::Named(.., Registration::Disk { mount, directory, .. }) = self { Some((mount, *directory)) } else { None } }

    pub(crate) fn paths(&self) -> Vec<PathBuf> {
        match self {
            Self::Named(.., Registration::Disk { mount, directory, .. }) => vec![mount.directory(*directory)],
            Self::Named(.., Registration::Shared { mount, directory, .. }) => vec![mount.directory(*directory), link(*directory)],
            Self::Anonymous(..) | Self::Named(.., Registration::Machine(_)) => Vec::new(),
        }
    }

    pub(crate) fn mismatch(&self, project: &Project, observed: &Volume) -> Option<String> {
        let is_recorded = match self {
            Self::Anonymous(..) => project.owns_volume(observed, None),
            Self::Named(.., Registration::Machine(_)) => matches(project, observed, None),
            Self::Named(.., Registration::Disk { mount, directory, .. }) => matches(project, observed, Some(&mount.directory(*directory))),
            Self::Named(.., Registration::Shared { directory, .. }) => matches(project, observed, Some(&link(*directory))),
        };
        let volume = self.entry();
        volume.refusal(Some(observed)).or_else(|| (!is_recorded).then(|| format!("volume {} no longer has the owner or mount recorded for {volume}", volume.name())))
    }

    // --- [RECEIPTS]

    fn agrees<Origin: PartialEq>(&self, stored: Option<&Receipt<Origin>>, recorded: Option<&Receipt<Origin>>) -> Result<(), DeploymentError> {
        let volume = self.entry();
        (stored == recorded).ok_or_else(|| refused(&volume.owner(), format!("the receipt of volume {} differs from the one the deployment recorded", volume.name())))
    }

    async fn review(&self, docker: &Docker, home: EngineHome<'_>, volume: Option<&Volume>, demand: Demand) -> Result<(), DeploymentError> {
        let machine = &machine(docker);
        match self {
            Self::Anonymous(..) => Ok(()),
            Self::Named(.., Registration::Machine(receipt)) => self.agrees(Receipt::read_all(machine, home, volume).await?.first(), volume.map(|_| receipt)),
            Self::Named(.., Registration::Disk { mount, directory, receipt }) => self.review_at(machine, (mount, *directory), receipt, demand).await,
            Self::Named(.., Registration::Shared { mount, directory, receipt }) => self.review_at(machine, (mount, *directory), receipt, demand).await,
        }
    }

    async fn review_at<Origin>(&self, machine: &Machine, (mount, directory): (&Mount, Uuid), receipt: &Receipt<Origin>, demand: Demand) -> Result<(), DeploymentError>
    where Origin: PartialEq + Serialize + DeserializeOwned {
        let directory = Owner::name(DIRECTORY, directory);
        let review = async |catalog: Catalog<Receipt<Origin>>| {
            let stored = catalog.owner(&directory);
            self.agrees(stored, stored.map(|_| receipt))?;
            Ok::<_, DeploymentError>(demand.admit(catalog.entry(directory.as_str()).await?).await?)
        };
        mount.catalog(machine, review).await
    }

    async fn confirm(&self, docker: &Docker, home: EngineHome<'_>, volume: Option<&Volume>) -> Result<(), DeploymentError> {
        self.review(docker, home, volume, Demand::Owned).await.map_err(|error| error.at(self.entry().owner()))
    }

    pub(crate) async fn observe(&self, project: &Project, docker: &Docker, home: EngineHome<'_>) -> Result<Option<Volume>, DeploymentError> {
        let owner = self.entry().owner();
        let volume = docker.volume(self.entry().name()).await.map_err(|error| DeploymentError::from(error).at(owner.clone()))?;
        self.confirm(docker, home, volume.as_ref()).await?;
        volume.as_ref().and_then(|observed| self.mismatch(project, observed)).map_or(Ok(volume), |reason| Err(refused(&owner, reason)))
    }

    // --- [REMOVAL]

    pub(crate) async fn require_removable(&self, docker: &Docker, volume: Option<&Volume>) -> Result<(), DeploymentError> {
        self.review(docker, EngineHome::System, volume, Demand::Removable).await.map_err(|error| error.at(self.entry().owner()))
    }

    pub(crate) async fn remove(&self, docker: &Docker, volume: Option<&Volume>, unregister: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let machine = &machine(docker);
        match self {
            Self::Anonymous(..) => unregister().await,
            Self::Named(.., Registration::Machine(receipt)) => {
                let removing = async {
                    self.require_removable(docker, volume).await?;
                    unregister().await?;
                    machine.root().place([(Receipt::path(&receipt.volume, EngineHome::System), Content::Absent)]).await?;
                    Ok::<_, DeploymentError>(())
                };
                while_locked(machine, EngineHome::System, removing).await
            }
            Self::Named(.., Registration::Shared { directory, .. }) => {
                self.require_removable(docker, volume).await?;
                unregister().await?;
                disconnect(machine, [*directory]).await
            }
            Self::Named(.., Registration::Disk { mount, directory, receipt }) => {
                let directory = Owner::name(DIRECTORY, *directory);
                let remove = async |catalog: Catalog<Receipt<Filesystem>>| {
                    let stored = catalog.owner(&directory);
                    self.agrees(stored, stored.map(|_| &**receipt))?;
                    let removal = catalog.entry(directory.as_str()).await?.removal().await?;
                    unregister().await?;
                    Ok::<_, DeploymentError>(removal.run().await?)
                };
                mount.catalog(machine, remove).await
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn machine(docker: &Docker) -> Machine {
    match docker.host() {
        zirbana_docker::Host::Ssh(client) => client.clone().into(),
        _ => Machine::LOCAL,
    }
}
