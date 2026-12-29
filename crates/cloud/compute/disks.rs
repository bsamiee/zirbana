use core::num::NonZero;
use std::path::PathBuf;

use bytesize::GIB;
use futures::future::join_all;
use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Comparison, Difference, Fixed, Identity, Location, Lookup, ObjectReference, Observation, Provider, ProviderError, Refusal, Resource, Supplier, SyncStatus, is_same};

use crate::machines::{DiskDisposition, DiskRetention, Machine, MachineDisk};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "digitalocean")]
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
    #[must_use]
    pub const fn growth(&self, bytes: NonZero<u64>, capabilities: Capabilities) -> SyncStatus {
        match self.bytes {
            None => SyncStatus::Refused(Refusal::State("growing a disk requires its current capacity")),
            Some(held) if !capabilities.fits(held, bytes) => SyncStatus::Refused(Refusal::Unsupported("a disk cannot shrink")),
            Some(held) if held >= bytes.get() => SyncStatus::Synced,
            Some(_) => SyncStatus::OutOfSync,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DiskKind {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iops: Option<NonZero<u32>> = None,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throughput: Option<NonZero<u32>> = None,
}

impl DiskKind {
    pub(crate) const fn has_rates(&self) -> bool { self.iops.is_some() || self.throughput.is_some() }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Attachment {
    pub machine: String,
    pub interface: Option<String> = None,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<GuestDevice> = None,
}

impl Attachment {
    #[must_use]
    pub fn is_at(&self, provider: Provider, machine: &str, interface: Option<&str>) -> bool {
        is_same(provider, &self.machine, machine) && interface.is_none_or(|wanted| self.interface.as_deref().is_some_and(|held| is_same(provider, wanted, held)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct GuestDevice {
    pub links: Vec<PathBuf>,
    pub serials: Vec<String> = Vec::new(),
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
        let (snapshots, provider): (&dyn Supplier<Snapshot>, _) = (account, account.provider());
        let found = snapshots.require(source).await?;
        let reason = if found.is_pending() { "the source snapshot is still being created" } else { "the source snapshot failed" };
        (found.ready && found.failure.is_none()).ok_or_else(|| provider.refuse(&source.identity.id, Refusal::State(reason)))?;
        let capabilities = Supplier::<Disk>::capabilities(account);
        found
            .observed
            .bytes
            .is_none_or(|size| capabilities.fits(size, self.bytes))
            .ok_or_else(|| provider.refuse(&source.identity.id, Refusal::Unsupported("a disk cannot be smaller than its source snapshot")))?;
        Ok(Some(found.identity))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::IntoStaticStr, strum::VariantNames)]
#[serde(rename_all = "kebab-case")]
pub enum Change<'input> {
    #[strum(serialize = "bytes")]
    Grow(NonZero<u64>),
    #[strum(serialize = "attached")]
    Attach(Placement<'input>),
    #[strum(serialize = "attached")]
    Detach(Placement<'input>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Placement<'input> {
    pub machine: &'input Observation<Machine>,
    pub interface: Option<&'input str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Slot<'attachment> {
    machine: &'attachment str,
    #[serde(skip_serializing_if = "Option::is_none")]
    interface: Option<&'attachment str>,
}

impl<'input> Placement<'input> {
    pub(crate) fn slot(&self) -> Slot<'input> { Slot { machine: &self.machine.identity.id, interface: self.interface } }

    pub(crate) fn occupied<'held>(&self, attached: &'held [Attachment]) -> Vec<Slot<'held>> {
        attached.iter().map(|held| Slot { machine: &held.machine, interface: held.interface.as_deref().filter(|_| self.interface.is_some()) }).collect()
    }

    pub fn accepts(&self, provider: Provider, disk: &Disk, identity: &Identity, location: &Location) -> Result<(), Refusal> {
        let is_this = |held: &MachineDisk| held.id.as_deref().is_some_and(|id| is_same(provider, id, &identity.id));
        let attached = &self.machine.observed.disks;
        let interface = self.interface.or_else(|| disk.default_interface.as_deref().filter(|_| !attached.iter().any(is_this)));
        let is_rival = |held: &MachineDisk| !is_this(held) && interface.zip(held.interface.as_deref()).is_some_and(|(wanted, held)| is_same(provider, wanted, held));
        location.contains(provider, &self.machine.location).ok_or(Refusal::Unsupported("it is in another location than the machine"))?;
        (!attached.iter().any(|held| held.boot && is_this(held))).ok_or(Refusal::Unsupported("the machine boots from it"))?;
        (!attached.iter().any(is_rival)).ok_or(Refusal::State("the machine holds another disk at the requested interface"))
    }
}

impl Resource for Disk {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;
    type Capabilities = Capabilities;

    const MANAGED: &'static [&'static str] = <Change<'static> as strum::VariantNames>::VARIANTS;

    fn compare(found: &Observation<Self>, change: &Change<'_>, provider: Provider, capabilities: Capabilities) -> Comparison {
        let attached = &found.observed.attached;
        let status = match (change, attached.as_slice()) {
            (Change::Grow(bytes), _) => found.observed.growth(*bytes, capabilities),
            (Change::Detach(_), []) => SyncStatus::Synced,
            (Change::Detach(place), [held]) if !held.is_at(provider, &place.machine.identity.id, None) => SyncStatus::Synced,
            (_, [_, _, ..]) => SyncStatus::Refused(Refusal::State("it has several attachments")),
            (Change::Attach(place) | Change::Detach(place), _) if let Err(reason) = place.accepts(provider, &found.observed, &found.identity, &found.location) => SyncStatus::Refused(reason),
            (Change::Attach(place) | Change::Detach(place), [held]) if !held.is_at(provider, &place.machine.identity.id, place.interface) =>
                SyncStatus::Refused(Refusal::State("it is attached to another machine or interface")),
            (Change::Attach(_), [_]) => SyncStatus::Synced,
            (Change::Attach(_), []) | (Change::Detach(_), [_]) => SyncStatus::OutOfSync,
        };
        let difference = match change {
            Change::Grow(bytes) => Difference::new("bytes", bytes, found.observed.bytes),
            Change::Attach(place) => Difference::new("attached", [place.slot()], place.occupied(attached)),
            Change::Detach(place) => Difference::new("attached", Vec::<Slot<'_>>::new(), place.occupied(attached)),
        };
        Comparison { is_changing: found.is_pending(), ..Comparison::of(status, difference) }
    }

    fn removal(found: &Observation<Self>) -> SyncStatus {
        match found.observed.attached.as_slice() {
            [_, ..] => SyncStatus::Refused(Refusal::State("it is attached to a machine")),
            [] if found.is_pending() => SyncStatus::Progressing,
            [] => SyncStatus::OutOfSync,
        }
    }
}

// --- [SNAPSHOTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Snapshot {
    pub bytes: Option<u64>,
    pub source: Option<String>,
    #[schemars(with = "Option<String>")]
    pub created_at: Option<Timestamp>,
}

impl Resource for Snapshot {
    type Request<'input> = &'input Observation<Disk>;
    type Change<'input> = Fixed;

    fn compare(_: &Observation<Self>, _: &Fixed, _: Provider, (): ()) -> Comparison { Comparison::default() }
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
    type Change<'input> = Fixed;

    fn compare(_: &Observation<Self>, _: &Fixed, _: Provider, (): ()) -> Comparison { Comparison::default() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
fn bytes(gibibytes: Option<impl TryInto<u64>>) -> Option<u64> { gibibytes?.try_into().ok()?.checked_mul(GIB) }

#[cfg(any(feature = "aws", feature = "digitalocean", feature = "google", feature = "incus"))]
fn require_stopped_machine(machine: &Observation<Machine>, provider: Provider) -> Result<(), ProviderError> {
    (machine.observed.power == crate::machines::PowerState::Stopped).ok_or_else(|| provider.refuse(&machine.identity.id, Refusal::State("an image is captured from a stopped machine")))
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
pub(crate) async fn owned_disks(disks: &dyn Supplier<Disk>, machine: &Observation<Machine>) -> Result<Vec<Observation<Disk>>, ProviderError> {
    let slots = machine.observed.disks.iter().filter(|_| machine.owner.is_some()).filter_map(|disk| Some((disk.id.as_deref()?, disk)));
    let own = slots.map(async |(id, slot)| {
        let disk = disks.read(Lookup::Id(id)).await?.filter(|disk| disk.owner == machine.owner);
        disk.map(|disk| exclusive(disks.provider(), machine, slot, &disk).map(|()| disk)).transpose()
    });
    join_all(own).await.into_iter().filter_map(Result::transpose).collect()
}

fn exclusive(provider: Provider, machine: &Observation<Machine>, slot: &MachineDisk, disk: &Observation<Disk>) -> Result<(), ProviderError> {
    let attached = matches!(disk.observed.attached.as_slice(), [held] if held.is_at(provider, &machine.identity.id, slot.interface.as_deref()));
    let ours = disk.owner == machine.owner || slot.boot && disk.owner.is_none();
    (ours && attached && disk.location.contains(provider, &machine.location)).ok_or_else(|| provider.refuse(&disk.identity.id, Refusal::Foreign))
}

pub async fn check_exclusive(disks: &dyn Supplier<Disk>, machine: &Observation<Machine>, disposition: Option<DiskDisposition>) -> Result<(), ProviderError> {
    let deleted = machine.observed.disks.iter().filter(|disk| disposition.map_or(disk.retention, |disposition| disposition.for_disk(disk)) == DiskRetention::Delete);
    let provider = disks.provider();
    let checks = deleted.filter_map(|disk| Some((disk.id.as_deref()?, disk))).map(async |(id, slot)| {
        let disk = disks.read(Lookup::Id(id)).await?.ok_or_else(|| provider.refuse(id, Refusal::Absent))?;
        exclusive(provider, machine, slot, &disk)
    });
    join_all(checks).await.into_iter().collect()
}
