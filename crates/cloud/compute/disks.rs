use core::num::NonZero;
use std::path::{Path, PathBuf};

use bytesize::GIB;
use futures::future::join_all;
use jiff::Timestamp;
use oci_spec::image::Arch;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Fixed, Identity, Location, Lookup, Observation, Provider, ProviderError, Recorded, Refusal, Resource, Standing, Supplier, is_same};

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Disk {
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<DiskKind>,
    pub attached: Vec<Attachment>,
}

impl Disk {
    #[must_use]
    pub fn growth(&self, bytes: NonZero<u64>, provider: Provider) -> Standing {
        let unit = if provider == Provider::Incus { 1 } else { GIB };
        match self.bytes {
            None => Standing::Refused(Refusal::State("growing a disk requires its current capacity")),
            Some(held) if held.div_ceil(unit) > bytes.get().div_ceil(unit) => Standing::Refused(Refusal::Unsupported("a disk cannot shrink")),
            Some(held) if held >= bytes.get() => Standing::Settled,
            Some(_) => Standing::Differs,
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
}

impl Attachment {
    #[must_use]
    pub fn is_at(&self, provider: Provider, machine: &str, interface: Option<&str>) -> bool {
        is_same(provider, &self.machine, machine) && interface.is_none_or(|wanted| self.interface.as_deref().is_some_and(|held| is_same(provider, wanted, held)))
    }

    #[must_use]
    pub fn guest_device(&self, provider: Provider, disk: &Identity, name: Option<&str>, kind: Option<&DiskKind>) -> Option<GuestDevice> {
        let interface = self.interface.as_deref();
        let by_id = |link: String| Path::new("/dev/disk/by-id").join(link);
        let (links, serials) = match (provider, kind) {
            (Provider::Aws, _) => {
                let xen = interface.and_then(|device| device.strip_prefix("/dev/sd").or_else(|| device.strip_prefix("/dev/xvd")));
                let links = xen.into_iter().flat_map(|slot| ["/dev/xvd", "/dev/sd"].map(|prefix| format!("{prefix}{slot}").into())).collect();
                (links, vec![disk.id.replace('-', ""), disk.id.clone()])
            }
            (Provider::Azure, _) => {
                let lun = interface?;
                (["/dev/disk/azure/data/by-lun/", "/dev/disk/azure/scsi1/lun"].map(|prefix| format!("{prefix}{lun}").into()).into(), Vec::new())
            }
            (Provider::Digitalocean, _) => (vec![by_id(format!("scsi-0DO_Volume_{}", name?))], Vec::new()),
            (Provider::Google, _) => (vec![by_id(format!("google-{}", interface?))], Vec::new()),
            #[cfg(feature = "incus")]
            (Provider::Incus, Some(kind)) => return incus::guest_device(interface?, kind),
            _ => return None,
        };
        Some(GuestDevice { links, serials })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestDevice {
    pub links: Vec<PathBuf>,
    pub serials: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct Request<'input> {
    pub bytes: NonZero<u64>,
    pub kind: Option<&'input DiskKind>,
    pub snapshot: Option<&'input Recorded>,
}

impl Request<'_> {
    pub async fn source(&self, snapshots: &dyn Supplier<Snapshot>) -> Result<Option<Identity>, ProviderError> {
        let Some(source) = self.snapshot else { return Ok(None) };
        let found = snapshots.require(source).await?;
        let reason = if is_pending(&found) { "the source snapshot is still being created" } else { "the source snapshot failed" };
        let provider = snapshots.provider();
        (found.ready && found.failure.is_none()).ok_or_else(|| provider.refuse(&source.identity.id, Refusal::State(reason)))?;
        let unit = if provider == Provider::Incus { 1 } else { GIB };
        found
            .observed
            .bytes
            .is_none_or(|size| size.div_ceil(unit) <= self.bytes.get().div_ceil(unit))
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

impl Placement<'_> {
    pub fn accepts(&self, provider: Provider, disk: &Identity, location: &Location) -> Result<(), Refusal> {
        let is_this = |held: &MachineDisk| held.id.as_deref().is_some_and(|id| is_same(provider, id, &disk.id));
        let attached = &self.machine.observed.disks;
        let interface = self.interface.or_else(|| match provider {
            Provider::Google | Provider::Incus if !attached.iter().any(is_this) => disk.id.rsplit('/').next(),
            _ => None,
        });
        let is_rival = |held: &MachineDisk| !is_this(held) && interface.zip(held.interface.as_deref()).is_some_and(|(wanted, held)| is_same(provider, wanted, held));
        location.contains(provider, &self.machine.location).ok_or(Refusal::Unsupported("it is in another location than the machine"))?;
        (!attached.iter().any(|held| held.boot && is_this(held))).ok_or(Refusal::Unsupported("the machine boots from it"))?;
        (!attached.iter().any(is_rival)).ok_or(Refusal::State("the machine holds another disk at the requested interface"))
    }
}

impl Resource for Disk {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;

    const MANAGED: &'static [&'static str] = <Change<'static> as strum::VariantNames>::VARIANTS;

    fn compare(found: &Observation<Self>, change: &Change<'_>, provider: Provider) -> Standing {
        let standing = match (change, found.observed.attached.as_slice()) {
            (Change::Grow(bytes), _) => found.observed.growth(*bytes, provider),
            (Change::Detach(_), []) => Standing::Settled,
            (Change::Detach(place), [held]) if !held.is_at(provider, &place.machine.identity.id, None) => Standing::Settled,
            (_, [_, _, ..]) => Standing::Refused(Refusal::State("it has several attachments")),
            (Change::Attach(place) | Change::Detach(place), _) if let Err(reason) = place.accepts(provider, &found.identity, &found.location) => Standing::Refused(reason),
            (Change::Attach(place) | Change::Detach(place), [held]) if !held.is_at(provider, &place.machine.identity.id, place.interface) =>
                Standing::Refused(Refusal::State("it is attached to another machine or interface")),
            (Change::Attach(_), [_]) => Standing::Settled,
            (Change::Attach(_), []) | (Change::Detach(_), [_]) => Standing::Differs,
        };
        defer_while_pending(found, standing)
    }

    fn removal(found: &Observation<Self>) -> Standing {
        defer_while_pending(found, if found.observed.attached.is_empty() { Standing::Differs } else { Standing::Refused(Refusal::State("it is attached to a machine")) })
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

    fn compare(_: &Observation<Self>, _: &Fixed, _: Provider) -> Standing { Standing::Settled }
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

    fn compare(_: &Observation<Self>, _: &Fixed, _: Provider) -> Standing { Standing::Settled }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) const fn is_pending<T>(found: &Observation<T>) -> bool { !found.ready && found.failure.is_none() }

pub(crate) const fn defer_while_pending<T>(found: &Observation<T>, standing: Standing) -> Standing {
    match standing {
        Standing::Settled | Standing::Differs if is_pending(found) => Standing::Underway,
        standing => standing,
    }
}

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
