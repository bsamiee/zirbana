use core::num::NonZero;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use crate::machines::{Instance, MachineIdentity};
use crate::resource::{Identity, Lookup, Observation, Scope, Submission, claimable, holder, is_same, recorded, removable};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "digitalocean")]
pub(crate) mod digitalocean;
#[cfg(feature = "google")]
pub(crate) mod google;
#[cfg(feature = "incus")]
mod incus;

// --- [VALUES] --------------------------------------------------------------------------

const GIBIBYTE: NonZero<u64> = NonZero::new(bytesize::GIB).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBSERVED]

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

// --- [PROVIDERS]

#[async_trait(?Send)]
pub trait DiskProvider: Scope {
    fn size_step(&self) -> NonZero<u64> { GIBIBYTE }

    async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submission, ProviderError>;

    async fn adopt(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn grow(&self, disk: &Observation<Disk>, bytes: NonZero<u64>, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn attach(&self, disk: &Observation<Disk>, machine: &Observation<Instance>, interface: Option<&str>, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn detach(&self, disk: &Observation<Disk>, held: &Attachment, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn delete(&self, disk: &Observation<Disk>, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Observation<()>>, ProviderError>;

    async fn create_snapshot(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError>;

    async fn delete_snapshot(&self, snapshot: &Observation<()>, request: Uuid) -> Result<Option<Operation>, ProviderError>;
}

#[derive(Debug, Clone)]
pub struct Disks(Arc<dyn DiskProvider>);

impl<P> From<P> for Disks
where P: DiskProvider + 'static
{
    fn from(provider: P) -> Self { Self(Arc::new(provider)) }
}

impl Disks {
    #[must_use]
    pub fn provider(&self) -> Provider { self.0.provider() }

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> { self.0.disk(lookup).await }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.0.status(operation).await }

    pub async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submission, ProviderError> { self.0.create(bytes, snapshot, owner).await }

    pub async fn adopt(&self, disk: &Identity, owner: Uuid) -> Result<Submission, ProviderError> {
        let operation = match claimable(self.provider(), self.read(Lookup::Id(&disk.id)).await?, (&disk.id, &disk.immutable), owner)? {
            Some(found) => self.0.adopt(&found, owner).await?,
            None => None,
        };
        Ok(Submission::new(&disk.id, operation))
    }

    pub async fn grow(&self, disk: &Identity, bytes: NonZero<u64>, owner: Option<Uuid>, request: Uuid) -> Result<Submission, ProviderError> {
        let found = self.recorded(disk, owner).await?;
        let steps = |size: u64| size.div_ceil(self.0.size_step().get());
        let operation = match found.observed.bytes.map(|held| steps(held).cmp(&steps(bytes.get()))) {
            Some(core::cmp::Ordering::Equal) => None,
            Some(core::cmp::Ordering::Greater) => return Err(self.refused(disk, "a disk cannot shrink")),
            Some(core::cmp::Ordering::Less) | None => self.0.grow(&found, bytes, request).await?,
        };
        Ok(Submission::new(&disk.id, operation))
    }

    pub async fn attach(&self, disk: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, owner: Option<Uuid>, request: Uuid) -> Result<Submission, ProviderError> {
        let (found, target) = futures::join!(self.recorded(disk, owner), holder(&*self.0, machine));
        let (found, target) = (found?, target?);
        let operation = match found.observed.attached.as_slice() {
            [] if interface.is_some_and(|wanted| target.observed.disks.iter().any(|held| held.interface.as_deref() == Some(wanted))) =>
                return Err(self.refused(disk, "the machine holds another disk at the requested interface")),
            [] => self.0.attach(&found, &target, interface, request).await?,
            [held] if is_same(self.provider(), &held.machine, machine.id) && interface.is_none_or(|wanted| held.interface.as_deref() == Some(wanted)) => None,
            _ => return Err(self.refused(disk, "it is attached to another machine or interface")),
        };
        Ok(Submission::new(&disk.id, operation))
    }

    pub async fn detach(&self, disk: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, owner: Option<Uuid>, request: Uuid) -> Result<Submission, ProviderError> {
        let (found, source) = futures::join!(self.recorded(disk, owner), holder(&*self.0, machine));
        let (found, source) = (found?, source?);
        let operation = match found.observed.attached.iter().find(|held| is_same(self.provider(), &held.machine, machine.id)) {
            None => None,
            Some(held) if interface.is_some_and(|expected| held.interface.as_deref() != Some(expected)) => return Err(self.refused(disk, "it is attached at another interface")),
            Some(_) if source.observed.disks.iter().any(|held| held.boot && held.id.as_deref().is_some_and(|id| is_same(self.provider(), id, &disk.id))) =>
                return Err(self.refused(disk, "the machine boots from it")),
            Some(held) => self.0.detach(&found, held, request).await?,
        };
        Ok(Submission::new(&disk.id, operation))
    }

    pub async fn delete(&self, disk: &Observation<Disk>, request: Uuid) -> Result<Submission, ProviderError> {
        let id = &disk.identity.id;
        let operation = match removable(self.provider(), self.read(Lookup::Id(id)).await?, disk)? {
            None => None,
            Some(found) if found.observed.attached.is_empty() => self.0.delete(&found, request).await?,
            Some(_) => return Err(self.refused(&disk.identity, "it is attached to a machine")),
        };
        Ok(Submission::new(id, operation))
    }

    pub async fn read_snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Observation<()>>, ProviderError> { self.0.snapshot(disk, lookup).await }

    pub async fn create_snapshot(&self, disk: &Identity, disk_owner: Option<Uuid>, owner: Uuid) -> Result<Submission, ProviderError> {
        self.0.create_snapshot(&self.recorded(disk, disk_owner).await?, owner).await
    }

    pub async fn delete_snapshot(&self, disk: Option<&Identity>, snapshot: &Observation<()>, request: Uuid) -> Result<Submission, ProviderError> {
        let id = &snapshot.identity.id;
        let operation = match removable(self.provider(), self.read_snapshot(disk, Lookup::Id(id)).await?, snapshot)? {
            Some(found) => self.0.delete_snapshot(&found, request).await?,
            None => None,
        };
        Ok(Submission::new(id, operation))
    }

    async fn recorded(&self, disk: &Identity, owner: Option<Uuid>) -> Result<Observation<Disk>, ProviderError> {
        recorded(self.provider(), self.read(Lookup::Id(&disk.id)).await?, MachineIdentity { id: &disk.id, immutable: &disk.immutable, owner })
    }

    fn refused(&self, disk: &Identity, reason: &'static str) -> ProviderError { ProviderError::configuration(self.provider(), &disk.id, reason) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
fn gibibytes(provider: Provider, bytes: NonZero<u64>) -> Result<NonZero<u32>, ProviderError> {
    let size = bytes.get().div_ceil(GIBIBYTE.get());
    u32::try_from(size).ok().and_then(NonZero::new).ok_or_else(|| ProviderError::sdk(provider, "represent the disk size in GiB")(size.to_string()))
}
