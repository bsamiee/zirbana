use core::num::NonZero;

use bytesize::GIB;
use futures::future::join_all;
use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Fixed, Identity, Lookup, Observation, Provider, ProviderError, Refusal, Resource, Standing, Supplier, is_same};

use crate::machines::{DiskDisposition, DiskRetention, Machine, MachineDisk};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
pub(crate) mod google;
#[cfg(feature = "incus")]
pub mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DISKS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disk {
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<DiskKind>,
    pub attached: Vec<Attachment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub machine: String,
    pub interface: Option<String> = None,
}

impl Attachment {
    #[must_use]
    pub fn is_at(&self, provider: Provider, machine: &str, interface: Option<&str>) -> bool {
        is_same(provider, &self.machine, machine) && interface.is_none_or(|wanted| self.interface.as_deref().is_some_and(|held| within(provider, wanted, held)))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Request<'input> {
    pub bytes: NonZero<u64>,
    pub kind: Option<&'input DiskKind>,
    pub snapshot: Option<&'input Identity>,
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

impl Resource for Disk {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;

    const MANAGED: &'static [&'static str] = <Change<'static> as strum::VariantNames>::VARIANTS;

    fn compare(found: &Observation<Self>, change: &Change<'_>, provider: Provider) -> Standing {
        let attached = found.observed.attached.as_slice();
        let is_at = |place: &Placement<'_>, interface: Option<&str>| attached.iter().any(|held| held.is_at(provider, &place.machine.identity.id, interface));
        let is_this = |held: &MachineDisk| held.id.as_deref().is_some_and(|id| is_same(provider, id, &found.identity.id));
        let is_rival = |held: &MachineDisk, interface: Option<&str>| !is_this(held) && interface.zip(held.interface.as_deref()).is_some_and(|(wanted, held)| is_same(provider, held, wanted));
        let standing = match change {
            Change::Grow(bytes) => match found.observed.bytes {
                Some(held) if held.div_ceil(GIB) > bytes.get().div_ceil(GIB) => Standing::Refused(Refusal::Unsupported("a disk cannot shrink")),
                Some(held) if held >= bytes.get() => Standing::Settled,
                _ => Standing::Differs,
            },
            Change::Attach(place) if is_at(place, place.interface) => Standing::Settled,
            Change::Attach(_) if !attached.is_empty() => Standing::Refused(Refusal::State("it is attached to another machine or interface")),
            Change::Attach(place) if place.machine.observed.disks.iter().any(|held| is_rival(held, place.interface)) =>
                Standing::Refused(Refusal::State("the machine holds another disk at the requested interface")),
            Change::Detach(place) if !is_at(place, None) => Standing::Settled,
            Change::Detach(place) if !is_at(place, place.interface) => Standing::Refused(Refusal::State("it is attached at another interface")),
            Change::Detach(place) if place.machine.observed.disks.iter().any(|held| held.boot && is_this(held)) => Standing::Refused(Refusal::Unsupported("the machine boots from it")),
            Change::Attach(_) | Change::Detach(_) => Standing::Differs,
        };
        settling(found, standing)
    }

    fn removal(found: &Observation<Self>) -> Standing {
        settling(found, if found.observed.attached.is_empty() { Standing::Differs } else { Standing::Refused(Refusal::State("it is attached to a machine")) })
    }
}

// --- [SNAPSHOTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub bytes: Option<u64>,
    pub source: Option<String>,
    pub created_at: Option<Timestamp>,
}

impl Resource for Snapshot {
    type Request<'input> = &'input Observation<Disk>;
    type Change<'input> = Fixed;

    fn compare(_: &Observation<Self>, _: &Fixed, _: Provider) -> Standing { Standing::Settled }
}

// --- [IMAGES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    pub architecture: Option<Arch>,
    pub minimum_disk_bytes: Option<u64>,
    pub created_at: Option<Timestamp>,
}

impl Resource for Image {
    type Request<'input> = &'input Observation<Machine>;
    type Change<'input> = Fixed;

    fn compare(_: &Observation<Self>, _: &Fixed, _: Provider) -> Standing { Standing::Settled }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn within(provider: Provider, interface: &str, held: &str) -> bool {
    let mut parts = held.split('/');
    interface.split('/').all(|wanted| parts.next().is_some_and(|part| is_same(provider, wanted, part)))
}

pub(crate) const fn is_busy<T>(found: &Observation<T>) -> bool { !found.ready && found.failure.is_none() }

pub(crate) const fn settling<T>(found: &Observation<T>, standing: Standing) -> Standing {
    match standing {
        Standing::Settled | Standing::Differs if is_busy(found) => Standing::Underway,
        standing => standing,
    }
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
fn bytes(gibibytes: Option<impl TryInto<u64>>) -> Option<u64> { gibibytes?.try_into().ok()?.checked_mul(GIB) }

#[cfg(any(feature = "azure", feature = "google"))]
async fn check_source(snapshots: &dyn Supplier<Snapshot>, source: Option<&Identity>) -> Result<(), ProviderError> {
    let Some(source) = source else { return Ok(()) };
    let found = snapshots.require(&zirbana_accounts::Recorded { identity: source.clone(), owner: None, account: None }).await?;
    let reason = if is_busy(&found) { "the source snapshot is still being created" } else { "the source snapshot failed" };
    found.ready.ok_or_else(|| snapshots.provider().refuse(&source.id, Refusal::State(reason)))
}

#[cfg(any(feature = "aws", feature = "digitalocean", feature = "google", feature = "incus"))]
fn check_stopped(machine: &Observation<Machine>, provider: Provider) -> Result<(), ProviderError> {
    (machine.observed.power == crate::machines::PowerState::Stopped).ok_or_else(|| provider.refuse(&machine.identity.id, Refusal::State("an image is captured from a stopped machine")))
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
pub(crate) async fn launched(disks: &dyn Supplier<Disk>, machine: &Observation<Machine>) -> Result<Vec<Observation<Disk>>, ProviderError> {
    let ids = machine.observed.disks.iter().filter(|_| machine.owner.is_some()).filter_map(|disk| disk.id.as_deref());
    let own = ids.map(async |id| disks.read(Lookup::Id(id)).await.map(|found| found.filter(|disk| disk.owner == machine.owner)));
    join_all(own).await.into_iter().filter_map(Result::transpose).collect()
}

pub async fn check_exclusive(disks: &dyn Supplier<Disk>, machine: &Observation<Machine>, disposition: Option<DiskDisposition>) -> Result<(), ProviderError> {
    let deleted = machine.observed.disks.iter().filter(|disk| disposition.map_or(disk.retention, |disposition| disposition.for_disk(disk)) == DiskRetention::Delete);
    let is_exclusive = |disk: &Observation<Disk>, boot: bool| {
        (disk.owner == machine.owner || boot && disk.owner.is_none()) && disk.observed.attached.iter().all(|held| held.is_at(disks.provider(), &machine.identity.id, None))
    };
    let checks = deleted.filter_map(|disk| Some((disk.id.as_deref()?, disk.boot))).map(async |(id, boot)| match disks.read(Lookup::Id(id)).await? {
        Some(disk) if is_exclusive(&disk, boot) => Ok(()),
        found => Err(disks.provider().refuse(id, if found.is_some() { Refusal::Foreign } else { Refusal::Absent })),
    });
    join_all(checks).await.into_iter().collect()
}
