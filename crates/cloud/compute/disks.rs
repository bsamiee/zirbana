use core::num::NonZero;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Progress, Provider, ProviderError};

use crate::machines::MachineIdentity;
use crate::resource::{Found, Identity, Lookup, Operation, Submitted};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "incus")]
pub mod incus;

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

macro_rules! dispatch {
    ($disks:expr, $provider:ident => $operation:expr) => {
        match $disks {
            #[cfg(feature = "aws")]
            Disks::Aws($provider) => $operation,
            #[cfg(feature = "azure")]
            Disks::Azure($provider) => $operation,
            #[cfg(feature = "digitalocean")]
            Disks::Digitalocean($provider) => $operation,
            #[cfg(feature = "google")]
            Disks::Google($provider) => $operation,
            #[cfg(feature = "incus")]
            Disks::Incus($provider) => $operation,
        }
    };
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Disks {
    #[cfg(feature = "aws")]
    Aws(aws::Disks),
    #[cfg(feature = "azure")]
    Azure(azure::Disks),
    #[cfg(feature = "digitalocean")]
    Digitalocean(digitalocean::Disks),
    #[cfg(feature = "google")]
    Google(google::Disks),
    #[cfg(feature = "incus")]
    Incus(incus::Disks),
}

impl Disks {
    #[must_use]
    pub const fn provider(&self) -> Provider {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(_) => Provider::Aws,
            #[cfg(feature = "azure")]
            Self::Azure(_) => Provider::Azure,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => Provider::Digitalocean,
            #[cfg(feature = "google")]
            Self::Google(_) => Provider::Google,
            #[cfg(feature = "incus")]
            Self::Incus(_) => Provider::Incus,
        }
    }

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Disk>>, ProviderError> { dispatch!(self, disks => disks.read(lookup).await) }

    pub async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submitted, ProviderError> {
        dispatch!(self, disks => disks.create(bytes, snapshot, owner).await)
    }

    pub async fn adopt(&self, disk: &Identity, owner: Uuid) -> Result<Submitted, ProviderError> { dispatch!(self, disks => disks.adopt(disk, owner).await) }

    pub async fn grow(&self, disk: &Identity, bytes: NonZero<u64>, owner: Option<Uuid>, request: Uuid) -> Result<Submitted, ProviderError> {
        dispatch!(self, disks => disks.grow(disk, bytes, owner, request).await)
    }

    pub async fn attach(&self, disk: &Identity, machine: MachineIdentity<'_>, slot: Option<&Slot>, owner: Option<Uuid>, request: Uuid) -> Result<Submitted, ProviderError> {
        dispatch!(self, disks => disks.attach(disk, machine, slot, owner, request).await)
    }

    pub async fn detach(&self, disk: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, owner: Option<Uuid>, request: Uuid) -> Result<Submitted, ProviderError> {
        dispatch!(self, disks => disks.detach(disk, machine, interface, owner, request).await)
    }

    pub async fn delete(&self, disk: &Found<Disk>, request: Uuid) -> Result<Submitted, ProviderError> {
        let owner = disk.owner.ok_or_else(|| ProviderError::configuration(self.provider(), &disk.identity.id, "deleting a disk requires its recorded owner"))?;
        match self.read(Lookup::Id(&disk.identity.id)).await? {
            None => Ok(Submitted::new(&disk.identity.id, None)),
            Some(current) if current.is_unchanged(self.provider(), disk) && current.observed.attached.is_empty() => dispatch!(self, disks => disks.delete(&current.identity, owner, request).await),
            Some(_) => Err(ProviderError::configuration(self.provider(), &disk.identity.id, "the disk's identity, owner or attachments changed")),
        }
    }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { dispatch!(self, disks => disks.status(operation.try_into()?).await) }

    pub async fn read_snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Found<()>>, ProviderError> { dispatch!(self, disks => disks.read_snapshot(disk, lookup).await) }

    pub async fn create_snapshot(&self, disk: &Identity, disk_owner: Option<Uuid>, owner: Uuid) -> Result<Submitted, ProviderError> {
        dispatch!(self, disks => disks.create_snapshot(disk, disk_owner, owner).await)
    }

    pub async fn delete_snapshot(&self, disk: Option<&Identity>, snapshot: &Found<()>, request: Uuid) -> Result<Submitted, ProviderError> {
        let owner = snapshot.owner.ok_or_else(|| ProviderError::configuration(self.provider(), &snapshot.identity.id, "deleting a snapshot requires its recorded owner"))?;
        match self.read_snapshot(disk, Lookup::Id(&snapshot.identity.id)).await? {
            None => Ok(Submitted::new(&snapshot.identity.id, None)),
            Some(current) if current.is_unchanged(self.provider(), snapshot) => dispatch!(self, disks => disks.delete_snapshot(&current.identity, owner, request).await),
            Some(_) => Err(ProviderError::configuration(self.provider(), &snapshot.identity.id, "the snapshot's identity or owner changed")),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
pub(crate) fn gibibytes(provider: Provider, bytes: NonZero<u64>) -> Result<NonZero<u32>, ProviderError> {
    let size = bytes.get().div_ceil(bytesize::ByteSize::gib(1).as_u64());
    u32::try_from(size).ok().and_then(NonZero::new).ok_or_else(|| ProviderError::sdk(provider, "represent the requested disk size in GiB")(size.to_string()))
}
