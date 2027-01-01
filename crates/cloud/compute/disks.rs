use core::num::NonZero;

use bytesize::GIB;
use futures::future::join_all;
use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Comparison, Difference, Identity, Location, Lookup, Mutations, Observation, Provider, ProviderError, Refusal, Resource, Supplier, SyncStatus};

use crate::attachments::{self, Attachment, Placement, Position, removal};
use crate::hardware::DiskKind;
use crate::machines::{DiskDisposition, DiskRetention, Machine, MachineDisk, PowerState};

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

impl Resource for Disk {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;
    type Capabilities = Capabilities;

    const KIND: &'static str = "disk";

    fn review(request: &Request<'_>, provider: Provider, capabilities: Capabilities) -> Result<(), ProviderError> {
        let is_sold = capabilities.sells_rates || !request.kind.is_some_and(DiskKind::has_rates);
        is_sold.ok_or_else(|| provider.refuse("a disk", Refusal::Unsupported("its supplier sells no IOPS or throughput apart from the disk")))?;
        let Some(source) = request.snapshot else { return Ok(()) };
        let refusal = match source.observed.bytes {
            _ if !source.is_ready() => Refusal::State("the source snapshot failed or is not ready"),
            Some(bytes) if !capabilities.fits(bytes, request.bytes) => Refusal::Unsupported("a disk cannot be smaller than its source snapshot"),
            Some(_) | None => return Ok(()),
        };
        Err(provider.refuse(&source.identity.id, refusal))
    }

    fn completion<'input>(request: &Self::Request<'input>) -> Option<Self::Change<'input>> { Some(Change::Grow(request.bytes)) }

    fn compare(disk: &Observation<Self>, change: &Change<'_>, capabilities: Capabilities) -> Comparison {
        let Observation { identity, location, observed, .. } = disk;
        match change {
            Change::Grow(bytes) => Comparison { is_changing: disk.is_pending(), ..Comparison::of(observed.growth(*bytes, capabilities), Difference::new("bytes", bytes, observed.bytes)) },
            Change::Attachment(change) => change.compare(disk, &observed.attached, |to| {
                let can_move = observed.attached.is_empty() || capabilities.takes_over_regional_disks && location.zone.is_none();
                can_move.ok_or(Refusal::Unsupported("its supplier takes no disk from another machine. Detach it there first"))?;
                to.accepts(observed, identity, location).map(|()| to)
            }),
        }
    }

    fn removal(disk: &Observation<Self>) -> SyncStatus { removal(disk, &disk.observed.attached) }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub allocation_unit: NonZero<u64> = const { NonZero::new(GIB).unwrap() },
    pub sells_rates: bool = true,
    pub takes_over_regional_disks: bool = false,
}

impl Capabilities {
    const fn fits(self, bytes: u64, limit: NonZero<u64>) -> bool { bytes.div_ceil(self.allocation_unit.get()) <= limit.get().div_ceil(self.allocation_unit.get()) }
}

#[derive(Debug, Clone, Copy)]
pub struct Request<'input> {
    pub bytes: NonZero<u64>,
    pub kind: Option<&'input DiskKind>,
    pub snapshot: Option<&'input Observation<Snapshot>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::From)]
#[serde(rename_all = "kebab-case")]
pub enum Change<'input> {
    Grow(NonZero<u64>),
    Attachment(attachments::Change<'input>),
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
    type Request<'input> = ImageRequest<'input>;
    type Capabilities = ImageCapabilities;

    const KIND: &'static str = "image";

    fn review(ImageRequest { machine, snapshot }: &ImageRequest<'_>, provider: Provider, ImageCapabilities { captures_snapshots }: ImageCapabilities) -> Result<(), ProviderError> {
        let refusal = match snapshot {
            Some(_) if !captures_snapshots => Refusal::Unsupported("its supplier captures the machine itself and no snapshot of it"),
            None if machine.observed.power != PowerState::Stopped => Refusal::State("an image is captured from a stopped machine or from a snapshot of it"),
            Some(_) | None => return Ok(()),
        };
        Err(provider.refuse(&machine.identity.id, refusal))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImageCapabilities {
    pub captures_snapshots: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct ImageRequest<'input> {
    pub machine: &'input Observation<Machine>,
    pub snapshot: Option<&'input str> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Placement<'_> {
    pub fn accepts(&self, disk: &Disk, identity: &Identity, location: &Location) -> Result<(), Refusal> {
        let slots = &self.machine.observed.disks;
        let own = slots.iter().find(|slot| slot.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&identity.id)));
        let interface = self.interface.or_else(|| disk.default_interface.as_deref().filter(|_| own.is_none()));
        let is_rival = |slot: &MachineDisk| own != Some(slot) && interface.zip(slot.interface.as_deref()).is_some_and(|(requested, current)| requested.eq_ignore_ascii_case(current));
        location.contains(&self.machine.location).ok_or(Refusal::Unsupported("it is in another location than the machine"))?;
        own.is_none_or(|slot| !slot.boot).ok_or(Refusal::Unsupported("the machine boots from it"))?;
        (!slots.iter().any(is_rival)).ok_or(Refusal::State("the machine holds another disk at the requested interface"))
    }
}

pub async fn mark<'work>(disks: &'work dyn Supplier<Disk>, machine: &Observation<Machine>, owner: Uuid) -> Result<Mutations<'work>, ProviderError> {
    let slots = machine.observed.disks.iter().filter(|_| machine.owner.is_some()).filter_map(|slot| Some((slot.id.as_deref()?, slot)));
    let own = slots.map(async |(id, slot)| {
        let disk = disks.find(Lookup::Id(id)).await?.filter(|disk| disk.owner == machine.owner);
        disk.map(|disk| exclusive(disks.provider(), machine, slot, disk)).transpose()
    });
    let own = join_all(own).await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
    let marking = own.into_iter().map(move |disk| {
        let step = disks.limits().step;
        async move { disks.finish(&disks.mark(&disk, owner).await?, "mark a disk of the server", step).await }
    });
    Ok(Mutations::new().then_each(marking))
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
    let place = Placement { machine, interface: slot.interface.as_deref() }.into();
    let is_ours = disk.owner == machine.owner || slot.boot && disk.owner.is_none();
    let is_alone = Position::of(&disk.observed.attached, None, Some(&place)) == Position::Target && disk.location.contains(&machine.location);
    if is_ours && is_alone { Ok(disk) } else { Err(provider.refuse(&disk.identity.id, Refusal::Foreign)) }
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
fn bytes(gibibytes: Option<impl TryInto<u64>>) -> Option<u64> { gibibytes?.try_into().ok()?.checked_mul(GIB) }
