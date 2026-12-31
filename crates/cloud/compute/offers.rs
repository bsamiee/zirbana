use core::{fmt, iter, num::NonZero};
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::{ByteSize, GIB};
use futures::future::{join, join_all, join4};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Location, Provider, ProviderError, Refusal, Scope, quotas::Quota};
use zirbana_costs::Gap;
use zirbana_costs::prices::Estimate;
use zirbana_costs::rates::{Rate, Unrated};

use crate::addresses::AddressFamily;
use crate::hardware::{DiskKind, Hardware};
use crate::machines::{BootDisk, Launch, NetworkAttachment, Request, Size};
use crate::quotas::Reservation;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;
#[cfg(feature = "hostinger")]
mod hostinger;
#[cfg(feature = "incus")]
mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Catalog: Scope {
    async fn offers(&self, machine: Option<&MachineOrder<'_>>, at: Timestamp) -> Result<Vec<Offer>, ProviderError>;

    async fn offer(&self, machine: &MachineOrder<'_>, at: Timestamp) -> Result<Offer, ProviderError> {
        let offer = self.provider().unique(machine.size, self.offers(Some(machine), at).await?)?;
        offer.ok_or_else(|| self.provider().refuse(machine.size, Refusal::Unsupported("the catalog lists no such size")))
    }

    async fn launch_orders(&self, _: &MachineOrder<'_>) -> Vec<Result<Order<'static>, ProviderError>> { Vec::new() }

    async fn estimate(&self, order: &Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        match order {
            Order::Server(machine) => self.offer(machine, at).await.map(|offer| offer.estimate),
            Order::Disk(_) | Order::Snapshot | Order::Image | Order::PublicAddress | Order::Address(_) =>
                Ok(Estimate::unknown(&self.provider().refuse(order, Refusal::Unsupported("the provider states no price for it")))),
        }
    }

    async fn quotas(&self, order: &Order<'_>, _: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        Err(self.provider().refuse(order, Refusal::Unsupported("the provider reports no account quota")))
    }

    async fn reservations(&self, _: &MachineOrder<'_>, _: Timestamp) -> Result<Vec<Reservation>, ProviderError> { Ok(Vec::new()) }

    async fn offering(&self, machine: &MachineOrder<'_>, at: Timestamp) -> Result<Offering, ProviderError> {
        let further = async { join_all(self.launch_orders(machine).await.into_iter().map(|order| quoted(self, order, at))).await };
        let server = Order::Server(machine);
        let (offer, quotas, further, reservations) = join4(self.offer(machine, at), self.quotas(&server, at), further, self.reservations(machine, at)).await;
        let (estimates, further): (Vec<_>, Vec<_>) = further.into_iter().unzip();
        let (offer, quotas) = (offer?, quotas.unwrap_or_else(|error| vec![Err(error)]));
        let estimate = iter::once(offer.estimate).chain(estimates).sum();
        let (quotas, uncounted): (Vec<_>, Vec<_>) = quotas.into_iter().chain(further.into_iter().flatten()).partition_result();
        let (reservations, unreserved) = reservations.map_or_else(|error| (Vec::new(), Some(error)), |reservations| (reservations, None));
        let gaps = uncounted.iter().chain(&unreserved).map(Gap::from).unique().collect();
        Ok(Offering { offer: Offer { estimate, ..offer }, quotas, reservations, gaps })
    }
}

// --- [ORDERS]

#[derive(Debug, Clone, Copy)]
pub struct MachineOrder<'input> {
    pub size: &'input Size,
    pub boot: BootDisk<'input> = BootDisk { bytes: None, kind: None },
    pub network: Option<&'input NetworkAttachment> = None,
    pub launch: Option<&'input dyn Launch> = None,
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google", feature = "hostinger"))]
impl<'input> MachineOrder<'input> {
    fn launch<Settings: Launch>(&self) -> Option<&'input Settings> { (self.launch? as &dyn core::any::Any).downcast_ref() }
}

impl<'input> From<Request<'input>> for MachineOrder<'input> {
    fn from(Request { size, boot, network, launch, .. }: Request<'input>) -> Self { Self { size, boot, network, launch: Some(launch) } }
}

#[derive(Debug, Clone, derive_more::Display)]
pub enum Order<'input> {
    #[display("{}", _0.size)]
    Server(&'input MachineOrder<'input>),
    #[display("a disk")]
    Disk(DiskOrder<'input>),
    #[display("a snapshot")]
    Snapshot,
    #[display("an image")]
    Image,
    #[display("a public address")]
    PublicAddress,
    #[display("a reserved address")]
    Address(AddressFamily<'input>),
}

#[derive(Debug, Clone)]
pub struct DiskOrder<'input> {
    pub bytes: NonZero<u64>,
    pub kind: Option<DiskKind> = None,
    pub current: Option<CurrentDisk<'input>> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrentDisk<'input> {
    pub id: &'input str,
    pub bytes: u64,
}

impl DiskOrder<'_> {
    pub fn added_bytes(&self) -> u64 { self.bytes.get().saturating_sub(self.current.map_or(0, |disk| disk.bytes)) }

    pub fn added_gibibytes(&self) -> u64 { self.bytes.get().div_ceil(GIB).saturating_sub(self.current.map_or(0, |disk| disk.bytes.div_ceil(GIB))) }

    #[cfg(any(feature = "azure", feature = "google"))]
    fn kind_or<'order>(&'order self, standard: &'order str) -> &'order str { self.kind.as_ref().map_or(standard, |kind| kind.name.as_str()) }
}

// --- [OFFERINGS]

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Offering {
    #[serde(flatten)]
    pub offer: Offer,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quotas: Vec<Quota>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reservations: Vec<Reservation>,
    #[serde(rename = "limitGaps", default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(description = "Limits that the provider does not publish, and quotas and reservations that could not be read.")]
    pub gaps: Vec<Gap>,
}

impl Offering {
    pub fn rate(&self) -> Result<Rate, Unrated> { self.offer.estimate.rate() }

    pub fn is_read(&self) -> bool { self.offer.estimate.is_read() && !self.gaps.iter().any(Gap::is_unread) }

    pub fn headroom(&self) -> Headroom<'_> {
        let slots = self.reservations.iter().map(|slots| u64::from(slots.available)).sum::<u64>();
        let limits = self.quotas.iter().filter_map(|quota| {
            let machines = quota.remaining().checked_div(quota.required)?;
            Some((if quota.counts_reservations { machines.saturating_add(slots) } else { machines }, quota))
        });
        let is_complete = self.gaps.is_empty();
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
        self.quotas.iter().try_for_each(|quota| write!(formatter, ", {quota}"))?;
        self.reservations.iter().try_for_each(|reservation| write!(formatter, ", {reservation}"))?;
        self.gaps.iter().try_for_each(|gap| write!(formatter, ", limit {gap}"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Headroom<'offering> {
    Unavailable,
    Limited { machines: u64, quota: &'offering Quota, is_complete: bool },
    Unlimited,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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
    pub locations: BTreeSet<Place>,
    #[serde(flatten)]
    pub estimate: Estimate = Estimate { .. },
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String> = Vec::new(),
}

impl Offer {
    pub fn is_unavailable(&self) -> bool { !self.locations.is_empty() && self.locations.iter().all(|place| place.availability == Availability::Unavailable) }
}

impl fmt::Display for Offer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let unreported = |is_missing: bool, subject: &str| is_missing.then(|| subject.to_owned());
        let parts = [self.name.clone(), self.hardware.to_string()].into_iter();
        let parts = parts.chain((self.free_tier_eligible == Some(true)).then(|| "eligible SKU for the free tier".to_owned())).chain(self.host_resources.iter().map(ToString::to_string));
        let parts = parts.chain(self.notes.iter().map(|note| format!("note: {note}")));
        let parts = parts.chain(self.storage.iter().map(ToString::to_string)).chain(unreported(self.storage.is_none(), "storage unreported"));
        let parts = parts.chain(self.locations.iter().map(ToString::to_string));
        let parts = parts.chain(unreported(self.locations.is_empty(), "no locations reported"));
        write!(formatter, "{}", parts.chain([self.estimate.to_string()]).format(", "))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Place {
    #[serde(flatten)]
    pub location: Location,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(description = "Country of a data center.")]
    pub country: Option<String> = None,
    pub availability: Availability,
}

impl fmt::Display for Place {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { location: Location { region, zone }, country, availability } = self;
        country.iter().try_for_each(|country| write!(out, "{country} "))?;
        write!(out, "{} {availability}", [region, zone].into_iter().flatten().format("/"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Availability {
    #[display("offered")]
    Offered,
    #[display("availability unknown")]
    Unknown,
    #[display("unavailable")]
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Storage {
    #[display("{} included storage", ByteSize::b(*_0))]
    Included(u64),
    #[display("{} local storage", ByteSize::b(*_0))]
    Local(u64),
    #[display("up to {} attached storage{}", ByteSize::b(*total_bytes), devices.map_or_default(|devices| format!(" across {devices} disks")))]
    AttachmentLimit { total_bytes: u64, devices: Option<u32> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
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

async fn quoted<Account: Catalog + ?Sized>(account: &Account, order: Result<Order<'_>, ProviderError>, at: Timestamp) -> (Estimate, Vec<Result<Quota, ProviderError>>) {
    match order {
        Err(error) => (Estimate::unknown(&error), vec![Err(error)]),
        Ok(order) => {
            let (estimate, quotas) = join(account.estimate(&order, at), account.quotas(&order, at)).await;
            (estimate.unwrap_or_else(|error| Estimate::unknown(&error)), quotas.unwrap_or_else(|error| vec![Err(error)]))
        }
    }
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn boot_disk(provider: Provider, bytes: Option<NonZero<u64>>, kind: Option<DiskKind>) -> Result<Order<'static>, ProviderError> {
    const UNSIZED: Refusal = Refusal::Unsupported("it takes the size of its image, which is not known. Give it a size to know its price");
    bytes.map(|bytes| Order::Disk(DiskOrder { bytes, kind, .. })).ok_or_else(|| provider.refuse("the boot disk", UNSIZED))
}

#[cfg(any(feature = "aws", feature = "digitalocean", feature = "google", feature = "hostinger", feature = "incus"))]
fn notes<'error>(failures: impl IntoIterator<Item = Option<&'error ProviderError>>) -> Vec<String> { failures.into_iter().flatten().map(|error| std::error::Report::new(error).to_string()).collect() }
