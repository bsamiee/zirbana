use core::num::NonZero;

use bytesize::GIB;
use futures::future::join_all;
use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Comparison, Condition, Difference, Identity, Location, Lookup, ObjectReference, Observation, Provider, ProviderError, Refusal, Resource, Supplier, SyncStatus};

use crate::attachments::{self, Attachment, Placement, removal};
use crate::fencing::{Evidence, Halted};
use crate::hardware::DiskKind;
use crate::machines::{DiskDisposition, DiskRetention, Machine, MachineDisk};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
pub(crate) mod azure;
#[cfg(feature = "digitalocean")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
mod digitalocean;
#[cfg(feature = "google")]
pub(crate) mod google;
#[cfg(feature = "incus")]
pub mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DISKS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub allocation_unit: NonZero<u64> = const { NonZero::new(GIB).unwrap() },
    pub takes_over_regional_disks: bool = false,
}

impl Capabilities {
    const fn fits(self, bytes: u64, limit: NonZero<u64>) -> bool { bytes.div_ceil(self.allocation_unit.get()) <= limit.get().div_ceil(self.allocation_unit.get()) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Disk {
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<DiskKind>,
    pub attached: Vec<Attachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_interface: Option<String> = None,
}

impl Disk {
    pub const fn growth(&self, bytes: NonZero<u64>, capabilities: Capabilities) -> SyncStatus {
        match self.bytes {
            None => SyncStatus::Refused(Refusal::State("growing a disk requires its current capacity")),
            Some(current) if !capabilities.fits(current, bytes) => SyncStatus::Refused(Refusal::Unsupported("a disk cannot shrink")),
            Some(current) if current >= bytes.get() => SyncStatus::Synced,
            Some(_) => SyncStatus::OutOfSync,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Request<'input> {
    pub bytes: NonZero<u64>,
    pub kind: Option<&'input DiskKind>,
    pub snapshot: Option<&'input ObjectReference>,
}

impl Request<'_> {
    pub async fn source(&self, account: &(impl Supplier<Disk> + Supplier<Snapshot>)) -> Result<Option<Identity>, ProviderError> {
        let Some(source) = self.snapshot else { return Ok(None) };
        let snapshots: &dyn Supplier<Snapshot> = account;
        let snapshot = snapshots.require(source).await?;
        let capabilities = Supplier::<Disk>::capabilities(account);
        let refusal = match (snapshot.condition, snapshot.observed.bytes) {
            (Condition::Failed(_), _) => Refusal::State("the source snapshot failed"),
            (Condition::Pending | Condition::Leaving, _) => Refusal::State("the source snapshot is not ready"),
            (Condition::Ready, Some(bytes)) if !capabilities.fits(bytes, self.bytes) => Refusal::Unsupported("a disk cannot be smaller than its source snapshot"),
            (Condition::Ready, _) => return Ok(Some(snapshot.identity)),
        };
        Err(snapshots.provider().refuse(&source.identity.id, refusal))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Change<'input> {
    Grow(NonZero<u64>),
    Attachment(attachments::Change<'input>),
}

impl Placement<'_> {
    pub fn accepts(&self, disk: &Disk, identity: &Identity, location: &Location) -> Result<(), Refusal> {
        let slots = &self.machine.observed.disks;
        let own = slot(self.machine, &identity.id);
        let interface = self.interface.or_else(|| disk.default_interface.as_deref().filter(|_| own.is_none()));
        let is_rival = |slot: &MachineDisk| own != Some(slot) && interface.zip(slot.interface.as_deref()).is_some_and(|(requested, current)| requested.eq_ignore_ascii_case(current));
        location.contains(&self.machine.location).ok_or(Refusal::Unsupported("it is in another location than the machine"))?;
        own.is_none_or(|slot| !slot.boot).ok_or(Refusal::Unsupported("the machine boots from it"))?;
        (!slots.iter().any(is_rival)).ok_or(Refusal::State("the machine holds another disk at the requested interface"))
    }
}

impl Resource for Disk {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;
    type Capabilities = Capabilities;

    const KIND: &'static str = "disk";
    const MANAGED: &'static [&'static str] = &["bytes", "attached"];

    fn compare(disk: &Observation<Self>, change: &Change<'_>, capabilities: Capabilities) -> Comparison {
        let Observation { identity, location, observed, .. } = disk;
        match change {
            Change::Grow(bytes) => Comparison { is_changing: disk.is_pending(), ..Comparison::of(observed.growth(*bytes, capabilities), Difference::new("bytes", bytes, observed.bytes)) },
            Change::Attachment(change) => {
                let obstacle = change.placement().and_then(|place| place.accepts(observed, identity, location).err());
                change.compare(disk, &observed.attached, capabilities.takes_over_regional_disks && location.zone.is_none(), obstacle)
            }
        }
    }

    fn removal(disk: &Observation<Self>) -> SyncStatus { removal(disk, &disk.observed.attached) }
}

// --- [EXCLUSIVITY]

#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exclusivity {
    pub mut(self) disk: Identity,
    pub mut(self) machine: Option<String>,
    pub mut(self) at: Timestamp,
}

impl Exclusivity {
    pub fn of(disk: &Observation<Disk>, machine: Option<&Attachment>, read_at: Timestamp) -> Option<Self> {
        let is_alone = !disk.is_pending() && disk.observed.attached.iter().all(|attachment| machine.is_some_and(|machine| attachment.is_on(machine)));
        is_alone.then(|| Self { disk: disk.identity.clone(), machine: disk.observed.attached.first().map(|attachment| attachment.machine.clone()), at: read_at })
    }

    pub async fn read(disks: &dyn Supplier<Disk>, disk: &ObjectReference, machine: Option<&Attachment>) -> Result<Option<Self>, ProviderError> {
        let read_at = Timestamp::now();
        disks.require(disk).await.map(|current| Self::of(&current, machine, read_at))
    }
}

#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Detachment {
    Complete(Exclusivity),
    Ready(Halted),
    Blocked,
    Underway,
    Elsewhere,
}

impl Detachment {
    pub fn of(disk: &Observation<Disk>, source: &Attachment, target: Option<&Attachment>, halted: Option<Halted>, read_at: Timestamp) -> Self {
        let (attached, has_arrived) = (&disk.observed.attached, |attachment: &Attachment| target.is_some_and(|target| attachment.is_on(target)));
        match (Exclusivity::of(disk, target, read_at), halted) {
            (Some(exclusivity), _) => Self::Complete(exclusivity),
            _ if !attached.iter().all(|attachment| attachment.is_on(source) || has_arrived(attachment)) => Self::Elsewhere,
            _ if attached.iter().all(has_arrived) => Self::Underway,
            (None, Some(halted)) if halted.evidence != Evidence::Suspended && Attachment::from(&halted).is_on(source) => Self::Ready(halted),
            (None, _) => Self::Blocked,
        }
    }
}

// --- [SNAPSHOTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Snapshot {
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String> = None,
    pub source: Option<String>,
    #[schemars(with = "Option<String>")]
    pub created_at: Option<Timestamp>,
}

impl Resource for Snapshot {
    type Request<'input> = &'input Observation<Disk>;

    const KIND: &'static str = "snapshot";
}

// --- [IMAGES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Image {
    #[schemars(with = "Option<String>")]
    pub architecture: Option<Arch>,
    pub minimum_disk_bytes: Option<u64>,
    #[schemars(with = "Option<String>")]
    pub created_at: Option<Timestamp>,
}

impl Resource for Image {
    type Request<'input> = &'input Observation<Machine>;

    const KIND: &'static str = "image";
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn owned(disks: &dyn Supplier<Disk>, machine: &Observation<Machine>) -> Result<Vec<Observation<Disk>>, ProviderError> {
    let slots = machine.observed.disks.iter().filter(|_| machine.owner.is_some()).filter_map(|slot| Some((slot.id.as_deref()?, slot)));
    let own = slots.map(async |(id, slot)| {
        let disk = disks.find(Lookup::Id(id)).await?.filter(|disk| disk.owner == machine.owner);
        disk.map(|disk| exclusive(disks.provider(), machine, slot, disk)).transpose()
    });
    join_all(own).await.into_iter().filter_map(Result::transpose).collect()
}

pub async fn check_exclusive(disks: &dyn Supplier<Disk>, machine: &Observation<Machine>, disposition: Option<DiskDisposition>) -> Result<(), ProviderError> {
    let deleted = machine.observed.disks.iter().filter(|slot| disposition.map_or(slot.retention, |disposition| disposition.for_disk(slot)) == DiskRetention::Delete);
    let checks = deleted.filter_map(|slot| Some((slot.id.as_deref()?, slot))).map(async |(id, slot)| {
        let disk = disks.find(Lookup::Id(id)).await?.ok_or_else(|| disks.provider().refuse(id, Refusal::Absent))?;
        exclusive(disks.provider(), machine, slot, disk).map(drop)
    });
    join_all(checks).await.into_iter().collect()
}

fn exclusive(provider: Provider, machine: &Observation<Machine>, slot: &MachineDisk, disk: Observation<Disk>) -> Result<Observation<Disk>, ProviderError> {
    let is_attached = matches!(disk.observed.attached.as_slice(), [attachment] if attachment.is_at(&Placement { machine, interface: slot.interface.as_deref() }.into()));
    let is_ours = disk.owner == machine.owner || slot.boot && disk.owner.is_none();
    if is_ours && is_attached && disk.location.contains(&machine.location) { Ok(disk) } else { Err(provider.refuse(&disk.identity.id, Refusal::Foreign)) }
}

fn slot<'machine>(machine: &'machine Observation<Machine>, disk: &str) -> Option<&'machine MachineDisk> {
    machine.observed.disks.iter().find(|slot| slot.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(disk)))
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
fn bytes(gibibytes: Option<impl TryInto<u64>>) -> Option<u64> { gibibytes?.try_into().ok()?.checked_mul(GIB) }

#[cfg(any(feature = "aws", feature = "digitalocean", feature = "google", feature = "incus"))]
fn check_stopped(machine: &Observation<Machine>, provider: Provider) -> Result<(), ProviderError> {
    (machine.observed.power == crate::machines::PowerState::Stopped).ok_or_else(|| provider.refuse(&machine.identity.id, Refusal::State("an image is captured from a stopped machine")))
}
