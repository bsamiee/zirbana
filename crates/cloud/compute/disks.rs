use core::{num::NonZero, ops::Deref};

use async_trait::async_trait;
use bytesize::GIB;
use futures::future::join_all;
use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::{Deserialize, Serialize, Serializer};
use zirbana_accounts::{Comparison, Difference, Fixed, Identity, Location, Lookup, ObjectReference, Observation, Provider, ProviderError, Refusal, Resource, Supplier, SyncStatus, is_same};

use crate::attachments::{Attachment, Move, Placement, Position, Slot};
use crate::fencing::{Evidence, Halted};
use crate::hardware::DiskKind;
use crate::machines::{AttachedDisks, DiskDisposition, DiskRetention, Machine, MachineDisk};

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

// --- [VALUES] --------------------------------------------------------------------------

const ELSEWHERE: Refusal = Refusal::State("it is attached to another machine or interface");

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
    #[must_use]
    pub const fn growth(&self, bytes: NonZero<u64>, capabilities: Capabilities) -> SyncStatus {
        match self.bytes {
            None => SyncStatus::Refused(Refusal::State("growing a disk requires its current capacity")),
            Some(current) if !capabilities.fits(current, bytes) => SyncStatus::Refused(Refusal::Unsupported("a disk cannot shrink")),
            Some(current) if current >= bytes.get() => SyncStatus::Synced,
            Some(_) => SyncStatus::OutOfSync,
        }
    }

    #[must_use]
    pub fn position(&self, provider: Provider, change: Move<'_>) -> Position { change.position(&self.attached, |slot| self.attached.iter().any(|attachment| attachment.is_at(provider, slot))) }
}

#[must_use]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Exclusivity {
    disk: Identity,
    machine: Option<String>,
    #[schemars(with = "String")]
    at: Timestamp,
}

impl Exclusivity {
    #[must_use]
    pub fn of(provider: Provider, disk: &Observation<Disk>, machine: Option<Slot<'_>>, read_at: Timestamp) -> Option<Self> {
        let is_alone = !disk.is_pending() && disk.observed.attached.iter().all(|attachment| machine.is_some_and(|machine| attachment.slot().is_on(provider, machine)));
        is_alone.then(|| Self { disk: disk.identity.clone(), machine: disk.observed.attached.first().map(|attachment| attachment.machine.clone()), at: read_at })
    }

    pub async fn read(disks: &dyn Supplier<Disk>, disk: &ObjectReference, machine: Option<Slot<'_>>) -> Result<Option<Self>, ProviderError> {
        let read_at = Timestamp::now();
        disks.require(disk).await.map(|current| Self::of(disks.provider(), &current, machine, read_at))
    }

    #[must_use]
    pub const fn disk(&self) -> &Identity { &self.disk }

    #[must_use]
    pub fn machine(&self) -> Option<&str> { self.machine.as_deref() }

    #[must_use]
    pub const fn at(&self) -> Timestamp { self.at }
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
    pub fn of(provider: Provider, disk: &Observation<Disk>, Move { source, target }: Move<'_>, halted: Option<Halted>, read_at: Timestamp) -> Self {
        let is_on = |attachment: &Attachment, machine: Option<Slot<'_>>| machine.is_some_and(|machine| attachment.slot().is_on(provider, machine));
        let attached = &disk.observed.attached;
        match (Exclusivity::of(provider, disk, target, read_at), halted) {
            (Some(exclusivity), _) => Self::Complete(exclusivity),
            _ if !attached.iter().all(|attachment| is_on(attachment, source) || is_on(attachment, target)) => Self::Elsewhere,
            _ if attached.iter().all(|attachment| is_on(attachment, target)) => Self::Underway,
            (None, Some(halted)) if halted.evidence() != Evidence::Suspended && source.is_some_and(|server| halted.slot().is_on(provider, server)) => Self::Ready(halted),
            (None, _) => Self::Blocked,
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
        let (snapshots, provider): (&dyn Supplier<Snapshot>, _) = (account, account.provider());
        let snapshot = snapshots.require(source).await?;
        let capabilities = Supplier::<Disk>::capabilities(account);
        let refusal = match (snapshot.ready, &snapshot.failure, snapshot.observed.bytes) {
            (_, Some(_), _) => Refusal::State("the source snapshot failed"),
            (false, None, _) => Refusal::State("the source snapshot is still being created"),
            (true, None, Some(bytes)) if !capabilities.fits(bytes, self.bytes) => Refusal::Unsupported("a disk cannot be smaller than its source snapshot"),
            (true, None, _) => return Ok(Some(snapshot.identity)),
        };
        Err(provider.refuse(&source.identity.id, refusal))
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
    ForceAttach(Placement<'input>),
    #[strum(serialize = "attached")]
    Detach(Placement<'input>),
    #[strum(serialize = "attached")]
    ForceDetach(#[serde(serialize_with = "halted_server")] &'input Halted),
}

impl Change<'_> {
    fn status(&self, disk: &Observation<Disk>, provider: Provider, capabilities: Capabilities) -> SyncStatus {
        let Observation { identity, location, observed, .. } = disk;
        let takes_over = capabilities.takes_over_regional_disks && location.zone.is_none();
        match (self, observed.attached.as_slice()) {
            (Self::Grow(bytes), _) => observed.growth(*bytes, capabilities),
            (Self::ForceDetach(halted), attached) if attached.iter().any(|attachment| attachment.slot().is_on(provider, halted.slot())) => SyncStatus::OutOfSync,
            (Self::ForceDetach(_), _) | (Self::Detach(_), []) => SyncStatus::Synced,
            (Self::Detach(place), [attachment]) if !attachment.slot().is_on(provider, place.slot()) => SyncStatus::Synced,
            (Self::Attach(_) | Self::Detach(_), [_, _, ..]) => SyncStatus::Refused(Refusal::State("it has several attachments")),
            (Self::Attach(place) | Self::ForceAttach(place) | Self::Detach(place), _) if let Err(reason) = place.accepts(provider, observed, identity, location) => SyncStatus::Refused(reason),
            (Self::Attach(place) | Self::ForceAttach(place), [attachment]) if attachment.is_at(provider, place.slot()) => SyncStatus::Synced,
            (Self::Detach(place), [attachment]) if !attachment.is_at(provider, place.slot()) => SyncStatus::Refused(ELSEWHERE),
            (Self::ForceAttach(_), [_, ..]) if !takes_over => SyncStatus::Refused(Refusal::Unsupported("its supplier takes no such disk from another machine. Detach it there first")),
            (Self::Attach(_), [_]) => SyncStatus::Refused(ELSEWHERE),
            (Self::Attach(_), []) | (Self::ForceAttach(_), _) | (Self::Detach(_), [_]) => SyncStatus::OutOfSync,
        }
    }

    fn difference(&self, disk: &Disk, provider: Provider) -> Difference {
        let attached = &disk.attached;
        match self {
            Self::Grow(bytes) => Difference::new("bytes", bytes, disk.bytes),
            Self::Attach(place) | Self::ForceAttach(place) => Difference::new("attached", [place.requested(attached)], place.occupied(attached)),
            Self::Detach(place) => Difference::new("attached", Vec::<Slot<'_>>::new(), place.occupied(attached)),
            Self::ForceDetach(halted) => {
                let remaining = attached.iter().filter(|attachment| !attachment.slot().is_on(provider, halted.slot()));
                Difference::new("attached", remaining.map(Attachment::slot).collect::<Vec<_>>(), attached.iter().map(Attachment::slot).collect::<Vec<_>>())
            }
        }
    }
}

impl Placement<'_> {
    pub fn accepts(&self, provider: Provider, disk: &Disk, identity: &Identity, location: &Location) -> Result<(), Refusal> {
        let is_this = |slot: &MachineDisk| slot.id.as_deref().is_some_and(|id| is_same(provider, id, &identity.id));
        let slots = &self.machine.observed.disks;
        let interface = self.interface.or_else(|| disk.default_interface.as_deref().filter(|_| !slots.iter().any(is_this)));
        let is_rival = |slot: &MachineDisk| !is_this(slot) && interface.zip(slot.interface.as_deref()).is_some_and(|(requested, current)| is_same(provider, requested, current));
        location.contains(provider, &self.machine.location).ok_or(Refusal::Unsupported("it is in another location than the machine"))?;
        (!slots.iter().any(|slot| slot.boot && is_this(slot))).ok_or(Refusal::Unsupported("the machine boots from it"))?;
        (!slots.iter().any(is_rival)).ok_or(Refusal::State("the machine holds another disk at the requested interface"))
    }
}

impl Resource for Disk {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;
    type Capabilities = Capabilities;

    const KIND: &'static str = "disk";
    const MANAGED: &'static [&'static str] = <Change<'static> as strum::VariantNames>::VARIANTS;

    fn compare(disk: &Observation<Self>, change: &Change<'_>, provider: Provider, capabilities: Capabilities) -> Comparison {
        let is_changing = disk.is_pending() && !matches!(change, Change::ForceDetach(_));
        Comparison { is_changing, ..Comparison::of(change.status(disk, provider, capabilities), change.difference(&disk.observed, provider)) }
    }

    fn removal(disk: &Observation<Self>) -> SyncStatus {
        match disk.observed.attached.as_slice() {
            [_, ..] => SyncStatus::Refused(Refusal::State("it is attached to a machine")),
            [] if disk.is_pending() => SyncStatus::Progressing,
            [] => SyncStatus::OutOfSync,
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
    type Change<'input> = Fixed;

    const KIND: &'static str = "snapshot";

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

    const KIND: &'static str = "image";

    fn compare(_: &Observation<Self>, _: &Fixed, _: Provider, (): ()) -> Comparison { Comparison::default() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
fn bytes(gibibytes: Option<impl TryInto<u64>>) -> Option<u64> { gibibytes?.try_into().ok()?.checked_mul(GIB) }

#[cfg(any(feature = "aws", feature = "digitalocean", feature = "google", feature = "incus"))]
fn require_stopped_machine(machine: &Observation<Machine>, provider: Provider) -> Result<(), ProviderError> {
    (machine.observed.power == crate::machines::PowerState::Stopped).ok_or_else(|| provider.refuse(&machine.identity.id, Refusal::State("an image is captured from a stopped machine")))
}

#[async_trait]
impl<Account: Supplier<Disk> + ?Sized> AttachedDisks for Account {
    async fn owned_disks(&self, machine: &Observation<Machine>) -> Result<Vec<Observation<()>>, ProviderError> {
        let slots = machine.observed.disks.iter().filter(|_| machine.owner.is_some()).filter_map(|disk| Some((disk.id.as_deref()?, disk)));
        let own = slots.map(async |(id, slot)| {
            let disk = self.find(Lookup::Id(id)).await?.filter(|disk| disk.owner == machine.owner);
            disk.map(|disk| exclusive(self.provider(), machine, slot, &disk).map(|()| disk.map(|_| ()))).transpose()
        });
        join_all(own).await.into_iter().filter_map(Result::transpose).collect()
    }

    async fn check_exclusive(&self, machine: &Observation<Machine>, disposition: Option<DiskDisposition>) -> Result<(), ProviderError> {
        let deleted = machine.observed.disks.iter().filter(|disk| disposition.map_or(disk.retention, |disposition| disposition.for_disk(disk)) == DiskRetention::Delete);
        let checks = deleted.filter_map(|disk| Some((disk.id.as_deref()?, disk))).map(async |(id, slot)| {
            let disk = self.find(Lookup::Id(id)).await?.ok_or_else(|| self.provider().refuse(id, Refusal::Absent))?;
            exclusive(self.provider(), machine, slot, &disk)
        });
        join_all(checks).await.into_iter().collect()
    }
}

fn exclusive(provider: Provider, machine: &Observation<Machine>, slot: &MachineDisk, disk: &Observation<Disk>) -> Result<(), ProviderError> {
    let is_attached = matches!(disk.observed.attached.as_slice(), [attachment] if attachment.is_at(provider, Placement { machine, interface: slot.interface.as_deref() }.slot()));
    let is_ours = disk.owner == machine.owner || slot.boot && disk.owner.is_none();
    (is_ours && is_attached && disk.location.contains(provider, &machine.location)).ok_or_else(|| provider.refuse(&disk.identity.id, Refusal::Foreign))
}

fn halted_server<S>(halted: &impl Deref<Target = Halted>, serializer: S) -> Result<S::Ok, S::Error>
where S: Serializer {
    halted.server().serialize(serializer)
}
