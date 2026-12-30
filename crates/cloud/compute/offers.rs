use core::{fmt, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::ErrorKind;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::StreamExt;
use futures::future::{join, join5};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::Serialize;
use zirbana_accounts::{Provider, ProviderError, Refusal, quotas::Quota};
use zirbana_costs::prices::Estimate;
use zirbana_costs::rates::{Rate, Unrated};

use crate::hardware::{DiskKind, Hardware};
use crate::machines::Size;
use crate::quotas::{Allowance, DiskOrder, MachineOrder, Order, Reservation};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub(crate) mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "digitalocean")]
pub(crate) mod digitalocean;
#[cfg(feature = "google")]
pub(crate) mod google;
#[cfg(feature = "hostinger")]
pub(crate) mod hostinger;
#[cfg(feature = "incus")]
pub(crate) mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Catalog: Allowance {
    async fn offers(&self, size: Option<&Size>, at: Timestamp) -> Result<Vec<Offer>, ProviderError>;

    async fn offer(&self, machine: &MachineOrder<'_>, at: Timestamp) -> Result<Offer, ProviderError> { listed(self, machine.size, at).await }

    async fn boot_disk(&self, _: &MachineOrder<'_>) -> Result<Option<BootVolume>, ProviderError> { Ok(None) }

    async fn has_public_address(&self, _: &MachineOrder<'_>) -> Result<bool, ProviderError> { Ok(false) }

    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        match order {
            Order::Server(machine) => self.offer(machine, at).await.map(|offer| offer.estimate),
            Order::Disk(_) | Order::Snapshot | Order::Image | Order::PublicAddress | Order::Address(_) => Ok(unpriced(self.provider(), order, "the provider states no price for it")),
        }
    }

    async fn offering(&self, machine: &MachineOrder<'_>, at: Timestamp) -> Result<Offering, ProviderError> {
        let boot = async {
            match self.boot_disk(machine).await.transpose()? {
                Ok(BootVolume { bytes, kind }) => Some(quoted(self, Order::Disk(DiskOrder { bytes, kind: kind.as_ref(), .. }), at).await),
                Err(error) => Some((Estimate::unknown(&error), vec![Err(error)])),
            }
        };
        let address = async {
            match self.has_public_address(machine).await {
                Ok(false) => None,
                Ok(true) => Some(quoted(self, Order::PublicAddress, at).await),
                Err(error) => Some((Estimate::unknown(&error), vec![Err(error)])),
            }
        };
        let server = self.quotas(Order::Server(machine), at).collect::<Vec<_>>();
        let (offer, server, boot, address, reservations) = join5(self.offer(machine, at), server, boot, address, self.reservations(machine, at)).await;
        let parts = [(Component::BootDisk, boot), (Component::PublicAddress, address)].into_iter().filter_map(|(component, part)| part.map(|(estimate, quotas)| ((component, estimate), quotas)));
        let (components, counted): (BTreeMap<_, _>, Vec<_>) = parts.unzip();
        let (quotas, uncounted): (Vec<_>, Vec<_>) = server.into_iter().chain(counted.into_iter().flatten()).partition_result();
        let (reservations, unreserved) = reservations.map_or_else(|error| (Vec::new(), Some(error)), |reservations| (reservations, None));
        let unknown = uncounted.iter().chain(&unreserved).map(|error| (error.kind() == ErrorKind::Unsupported, Report::new(error).to_string())).unique();
        let (unpublished, unread) = unknown.partition_map(|(is_unpublished, reason)| if is_unpublished { Either::Left(reason) } else { Either::Right(reason) });
        Ok(Offering { offer: offer?, components, quotas, reservations, unpublished, unread })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootVolume {
    pub bytes: NonZero<u64>,
    pub kind: Option<DiskKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Component {
    #[display("boot disk")]
    BootDisk,
    #[display("public address")]
    PublicAddress,
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Offering {
    #[serde(flatten)]
    pub offer: Offer,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub components: BTreeMap<Component, Estimate>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub quotas: Vec<Quota>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Reservation>")]
    pub reservations: Vec<Reservation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>", description = "Limits that the provider does not publish.")]
    pub unpublished: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>", description = "Quotas and reservations that could not be read, each with its reason.")]
    pub unread: Vec<String>,
}

impl Offering {
    pub fn estimates(&self) -> impl Iterator<Item = &Estimate> { iter::once(&self.offer.estimate).chain(self.components.values()) }

    pub fn rate(&self) -> Result<Rate, Unrated> { Rate::sum(self.estimates().map(Estimate::rate)) }

    #[must_use]
    pub fn headroom(&self) -> Headroom<'_> {
        let slots = self.reservations.iter().map(|slots| u64::from(slots.available)).sum::<u64>();
        let limits = self.quotas.iter().filter_map(|quota| {
            let machines = quota.remaining().checked_div(quota.required)?;
            Some((if quota.counts_reservations { machines.saturating_add(slots) } else { machines }, quota))
        });
        let is_complete = self.unpublished.is_empty() && self.unread.is_empty();
        match limits.min_by_key(|(machines, _)| *machines) {
            _ if self.offer.is_unavailable() => Headroom::Unavailable,
            Some((machines, quota)) => Headroom::Limited { machines, quota, is_complete },
            None if is_complete => Headroom::Unlimited,
            None => Headroom::Unknown,
        }
    }
}

impl fmt::Display for Offering {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.offer)?;
        self.components.iter().try_for_each(|(component, estimate)| write!(formatter, ", {component}: {estimate}"))?;
        self.quotas.iter().try_for_each(|quota| write!(formatter, ", {quota}"))?;
        self.reservations.iter().try_for_each(|reservation| write!(formatter, ", {reservation}"))?;
        self.unpublished.iter().try_for_each(|limit| write!(formatter, ", unpublished limit: {limit}"))?;
        self.unread.iter().try_for_each(|reason| write!(formatter, ", limit not read: {reason}"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Headroom<'offering> {
    Unavailable,
    Limited { machines: u64, quota: &'offering Quota, is_complete: bool },
    Unlimited,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    pub provider: Provider,
    pub name: String,
    #[serde(flatten)]
    pub hardware: Hardware,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_tier_eligible: Option<bool> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_resources: Option<HostResources> = None,
    pub storage: Option<Storage>,
    pub locations: BTreeSet<Location>,
    #[serde(flatten)]
    pub estimate: Estimate = Estimate { .. },
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String> = Vec::new(),
}

impl Offer {
    #[must_use]
    pub fn is_unavailable(&self) -> bool { !self.locations.is_empty() && self.locations.iter().all(|location| location.availability == Availability::Unavailable) }
}

impl fmt::Display for Offer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let unreported = |is_missing: bool, subject: &str| is_missing.then(|| subject.to_owned());
        let parts = [self.name.clone(), self.hardware.to_string()].into_iter();
        let parts = parts.chain((self.free_tier_eligible == Some(true)).then(|| "eligible SKU for the free tier".to_owned())).chain(self.host_resources.iter().map(ToString::to_string));
        let parts = parts.chain(self.notes.iter().map(|note| format!("note: {note}")));
        let parts = parts.chain(self.storage.iter().map(ToString::to_string)).chain(unreported(self.storage.is_none(), "storage unreported"));
        let parts = parts.chain(self.locations.iter().map(|Location { kind, id, availability }| format!("{kind}{id} {availability}")));
        let parts = parts.chain(unreported(self.locations.is_empty(), "no locations reported"));
        write!(formatter, "{}", parts.chain([self.estimate.to_string()]).format(", "))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
pub struct Location {
    #[serde(flatten)]
    pub kind: LocationKind,
    pub id: String,
    pub availability: Availability,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum LocationKind {
    #[display("region ")]
    Region,
    #[display("zone {}", region.as_ref().map_or_default(|region| format!("{region}/")))]
    Zone { region: Option<String> },
    #[display("{}data center ", country.as_ref().map_or_default(|country| format!("{country} ")))]
    DataCenter { country: Option<String> },
    #[display("project ")]
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Availability {
    #[display("offered")]
    Offered,
    #[display("availability unknown")]
    Unknown,
    #[display("unavailable")]
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Storage {
    #[display("{} included storage", ByteSize::b(*_0))]
    Included(u64),
    #[display("{} local storage", ByteSize::b(*_0))]
    Local(u64),
    #[display("up to {} attached storage{}", ByteSize::b(*total_bytes), devices.map_or_default(|devices| format!(" across {devices} disks")))]
    AttachmentLimit { total_bytes: u64, devices: Option<u32> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[display(
    "responding host {architecture} has {cpu_threads} CPU threads{} and {} of {} memory in use at {observed}",
    gpus.map_or_default(|gpus| format!(", {gpus} GPUs")),
    ByteSize::b(*used_memory_bytes),
    ByteSize::b(*memory_bytes)
)]
pub struct HostResources {
    pub architecture: String,
    pub cpu_threads: u64,
    pub gpus: Option<u32>,
    pub memory_bytes: u64,
    pub used_memory_bytes: u64,
    #[schemars(with = "String")]
    pub observed: Timestamp,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn listed<Account: Catalog + ?Sized>(account: &Account, size: &Size, at: Timestamp) -> Result<Offer, ProviderError> {
    let offer = account.provider().unique(size, account.offers(Some(size), at).await?)?;
    offer.ok_or_else(|| account.provider().refuse(size, Refusal::Unsupported("the catalog lists no such size")))
}

async fn quoted<Account: Catalog + ?Sized>(account: &Account, order: Order<'_>, at: Timestamp) -> (Estimate, Vec<Result<Quota, ProviderError>>) {
    let (estimate, quotas) = join(account.estimate(order, at), account.quotas(order, at).collect()).await;
    (estimate.unwrap_or_else(|error| Estimate::unknown(&error)), quotas)
}

fn unpriced(provider: Provider, order: Order<'_>, reason: &'static str) -> Estimate { Estimate::unknown(&provider.refuse(order, Refusal::Unsupported(reason))) }

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn boot_volume(provider: Provider, bytes: Option<NonZero<u64>>, kind: Option<DiskKind>) -> Result<Option<BootVolume>, ProviderError> {
    const UNSIZED: Refusal = Refusal::Unsupported("it takes the size of its image, which is not known. Give it a size to know its price");
    bytes.map(|bytes| Some(BootVolume { bytes, kind })).ok_or_else(|| provider.refuse("the boot disk", UNSIZED))
}

#[cfg(any(feature = "aws", feature = "digitalocean", feature = "google", feature = "hostinger", feature = "incus"))]
fn notes<'error>(failures: impl IntoIterator<Item = Option<&'error ProviderError>>) -> Vec<String> { failures.into_iter().flatten().map(|error| Report::new(error).to_string()).collect() }
