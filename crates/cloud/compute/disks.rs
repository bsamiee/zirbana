use core::num::NonZero;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Progress, ProviderError};

use crate::machines::MachineIdentity;
use crate::resource::{Found, Identity, Lookup, Operation, Submitted, providers};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub(crate) mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "digitalocean")]
pub(crate) mod digitalocean;
#[cfg(feature = "google")]
pub(crate) mod google;
#[cfg(feature = "incus")]
pub(crate) mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disk {
    pub bytes: Option<u64>,
    pub attached: Vec<Attachment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub machine: String,
    pub interface: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slot {
    Device(String),
    Lun(u32),
}

providers! {
    #[derive(Debug, Clone)]
    Disks as disks {
        "aws" Aws(crate::machines::aws::Region),
        "azure" Azure(crate::machines::azure::ResourceGroup),
        "digitalocean" Digitalocean(crate::machines::digitalocean::Region),
        "google" Google(crate::machines::google::Zone),
        "incus" Incus(crate::machines::incus::Project),
    }
}

impl Disks {
    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Disk>>, ProviderError> { disks!(self, disks => disks.read_disk(lookup).await) }

    pub async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submitted, ProviderError> {
        disks!(self, disks => disks.create_disk(bytes, snapshot, owner).await)
    }

    pub async fn adopt(&self, disk: &Identity, owner: Uuid) -> Result<Submitted, ProviderError> { disks!(self, disks => disks.adopt_disk(disk, owner).await) }

    pub async fn grow(&self, disk: &Identity, bytes: NonZero<u64>, owner: Option<Uuid>, request: Uuid) -> Result<Submitted, ProviderError> {
        disks!(self, disks => disks.grow_disk(disk, bytes, owner, request).await)
    }

    pub async fn attach(&self, disk: &Identity, machine: MachineIdentity<'_>, slot: Option<&Slot>, owner: Option<Uuid>, request: Uuid) -> Result<Submitted, ProviderError> {
        disks!(self, disks => disks.attach_disk(disk, machine, slot, owner, request).await)
    }

    pub async fn detach(&self, disk: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, owner: Option<Uuid>, request: Uuid) -> Result<Submitted, ProviderError> {
        disks!(self, disks => disks.detach_disk(disk, machine, interface, owner, request).await)
    }

    pub async fn delete(&self, disk: &Found<Disk>, request: Uuid) -> Result<Submitted, ProviderError> {
        let owner = disk.owner.ok_or_else(|| ProviderError::configuration(self.provider(), &disk.identity.id, "deleting a disk requires its recorded owner"))?;
        match self.read(Lookup::Id(&disk.identity.id)).await? {
            None => Ok(Submitted::unchanged(&disk.identity.id)),
            Some(current) if current.is_unchanged(self.provider(), disk) && current.observed.attached.is_empty() => disks!(self, disks => disks.delete_disk(&current.identity, owner, request).await),
            Some(_) => Err(ProviderError::configuration(self.provider(), &disk.identity.id, "the disk's identity, owner or attachments changed")),
        }
    }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { disks!(self, disks => disks.status(operation.try_into()?).await) }

    pub async fn read_snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Found<()>>, ProviderError> { disks!(self, disks => disks.read_snapshot(disk, lookup).await) }

    pub async fn create_snapshot(&self, disk: &Identity, disk_owner: Option<Uuid>, owner: Uuid) -> Result<Submitted, ProviderError> {
        disks!(self, disks => disks.create_snapshot(disk, disk_owner, owner).await)
    }

    pub async fn delete_snapshot(&self, disk: Option<&Identity>, snapshot: &Found<()>, request: Uuid) -> Result<Submitted, ProviderError> {
        let owner = snapshot.owner.ok_or_else(|| ProviderError::configuration(self.provider(), &snapshot.identity.id, "deleting a snapshot requires its recorded owner"))?;
        match self.read_snapshot(disk, Lookup::Id(&snapshot.identity.id)).await? {
            None => Ok(Submitted::unchanged(&snapshot.identity.id)),
            Some(current) if current.is_unchanged(self.provider(), snapshot) => disks!(self, disks => disks.delete_snapshot(&current.identity, owner, request).await),
            Some(_) => Err(ProviderError::configuration(self.provider(), &snapshot.identity.id, "the snapshot's identity or owner changed")),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
pub(crate) fn gibibytes(provider: zirbana_accounts::Provider, bytes: NonZero<u64>) -> Result<NonZero<u32>, ProviderError> {
    let size = bytes.get().div_ceil(bytesize::ByteSize::gib(1).as_u64());
    u32::try_from(size).ok().and_then(NonZero::new).ok_or_else(|| ProviderError::sdk(provider, "represent the requested disk size in GiB")(size.to_string()))
}
