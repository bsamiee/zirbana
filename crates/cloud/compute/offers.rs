use core::fmt;
use std::collections::BTreeSet;
use std::error::Report;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::{StreamExt, future::join3};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_costs::prices::Estimate;

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use crate::disks;
use crate::hardware::Hardware;
use crate::machines::{BootDisk, Size};
use crate::quotas::{Allowance, Order, Quota, Reservation};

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

    async fn offer(&self, size: &Size, at: Timestamp) -> Result<Offer, ProviderError> {
        let offer = self.provider().unique(size, self.offers(Some(size), at).await?)?;
        offer.ok_or_else(|| self.provider().refuse(size, Refusal::Unsupported("the catalog lists no such size")))
    }

    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        match order {
            Order::Machine(size) => self.offer(size, at).await.map(|offer| offer.estimate),
            Order::Disk(_) | Order::Snapshot | Order::Image | Order::Address(_) => Ok(Estimate::default()),
        }
    }

    fn boot_disk<'order>(&self, _: BootDisk<'order>) -> Option<Result<Order<'order>, &'static str>> { None }

    async fn offering(&self, size: &Size, at: Timestamp) -> Result<Offering, ProviderError> {
        let order = Order::Machine(size);
        let (offer, quotas, reservations) = join3(self.offer(size, at), self.quotas(order, at).collect::<Vec<_>>(), self.reservations(size, at)).await;
        let (quotas, uncounted): (Vec<_>, Vec<_>) = quotas.into_iter().partition_result();
        let (reservations, unreserved) = reservations.map_or_else(|error| (Vec::new(), Some(error)), |reservations| (reservations, None));
        let unread = |(subject, error): (&str, ProviderError)| format!("{subject} could not be read: {}", Report::new(error));
        let unread = uncounted.into_iter().map(|error| ("quotas", error)).chain(unreserved.map(|error| ("reservations", error))).map(unread);
        let offer = offer?;
        Ok(Offering { offer: Offer { notes: offer.notes.into_iter().chain(unread).collect(), ..offer }, quotas, reservations })
    }
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Offering {
    #[serde(flatten)]
    pub offer: Offer,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub quotas: Vec<Quota>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Reservation>")]
    pub reservations: Vec<Reservation>,
}

impl fmt::Display for Offering {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.offer)?;
        self.quotas.iter().try_for_each(|quota| write!(formatter, ", {quota}"))?;
        self.reservations.iter().try_for_each(|reservation| write!(formatter, ", {reservation}"))
    }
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
    pub estimate: Estimate = Estimate { prices: Vec::new(), warnings: Vec::new() },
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
    #[display("{} included storage", ByteSize::b(*_0).display().iec())]
    Included(u64),
    #[display("{} local storage", ByteSize::b(*_0).display().iec())]
    Local(u64),
    #[display("up to {} attached storage{}", ByteSize::b(*total_bytes).display().iec(), devices.map_or_default(|devices| format!(" across {devices} disks")))]
    AttachmentLimit { total_bytes: u64, devices: Option<u32> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[display(
    "responding host {architecture} has {cpu_threads} CPU threads{} and {} of {} memory in use at {observed}",
    gpus.map_or_default(|gpus| format!(", {gpus} GPUs")),
    ByteSize::b(*used_memory_bytes).display().iec(),
    ByteSize::b(*memory_bytes).display().iec()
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

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn boot_order(BootDisk { bytes, kind }: BootDisk<'_>) -> Result<Order<'_>, &'static str> {
    let bytes = bytes.ok_or("the boot disk takes the size of its image and is billed beside the machine, so its price is known once the order states a size")?;
    Ok(Order::Disk(disks::Request { bytes, kind, snapshot: None }))
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn beside_capacity(is_billed: bool) -> Option<String> { is_billed.then(|| "provisioned IOPS and throughput are billed beside this capacity".to_owned()) }

#[cfg(any(feature = "aws", feature = "digitalocean", feature = "google", feature = "hostinger", feature = "incus"))]
fn notes<'error>(failures: impl IntoIterator<Item = Option<&'error ProviderError>>) -> Vec<String> { failures.into_iter().flatten().map(|error| Report::new(error).to_string()).collect() }
