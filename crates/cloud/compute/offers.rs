use core::{fmt, num::NonZero};
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::{ByteSize, GIB};
use futures::future::{join_all, join3};
use itertools::{Itertools, chain};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Location, Provider, ProviderError, Refusal, Scope, quotas::Quota};
use zirbana_costs::{Gap, Partial, prices::Price, quotes::Quote};

use crate::addresses::AddressFamily;
use crate::hardware::{DiskKind, Hardware, unlisted};
use crate::machines::MachineOrder;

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
    async fn offers(&self, machine: Option<&MachineOrder>, at: Timestamp) -> Result<Vec<Offer>, ProviderError>;

    async fn quotas(&self, machine: &MachineOrder, _: Timestamp) -> Result<Partial<Quota>, ProviderError> {
        Err(self.provider().refuse(&machine.size, Refusal::Unsupported("the provider reports no account quota")))
    }

    async fn launch_orders(&self, _: &MachineOrder) -> Vec<Result<Order<'static>, ProviderError>> { Vec::new() }

    async fn quote<'order>(&'order self, order: &'order Order<'_>, _: Timestamp) -> Result<Quote<'order>, ProviderError> {
        Ok(Quote::unknown(&self.provider().refuse(order, Refusal::Unsupported("the provider states no price and no quota for it"))))
    }

    async fn offer(&self, machine: &MachineOrder, at: Timestamp) -> Result<Offer, ProviderError> {
        let quoted = async |order: Result<Order<'static>, ProviderError>| {
            let quote = match &order {
                Ok(order) => self.quote(order, at).await.unwrap_or_else(|error| Quote::unknown(&error)),
                Err(error) => Quote::unknown(error),
            };
            quote.read().await
        };
        let launched = async { join_all(self.launch_orders(machine).await.into_iter().map(quoted)).await };
        let (offers, quotas, launched) = join3(self.offers(Some(machine), at), self.quotas(machine, at), launched).await;
        let offer = self.provider().unique(&machine.size, offers?)?.ok_or_else(|| unlisted(self.provider(), &machine.size))?;
        let machine = [(offer.estimate, offer.limits), (Partial::default(), quotas.into())];
        let (estimate, limits) = machine.into_iter().chain(launched).unzip();
        Ok(Offer { estimate, limits, ..offer })
    }
}

// --- [ORDERS]

#[derive(Debug, Clone, derive_more::Display)]
pub enum Order<'input> {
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

impl DiskOrder<'_> {
    pub fn added_bytes(&self) -> u64 { self.bytes.get().saturating_sub(self.current.map_or(0, |disk| disk.bytes)) }
    pub fn added_gibibytes(&self) -> u64 { self.bytes.get().div_ceil(GIB).saturating_sub(self.current.map_or(0, |disk| disk.bytes.div_ceil(GIB))) }

    #[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
    fn rates(&self) -> [Option<u64>; 2] { self.kind.as_ref().map_or([None; 2], |kind| [kind.iops, kind.throughput]).map(|rate| rate.map(|rate| rate.get().into())) }

    #[cfg(any(feature = "azure", feature = "google"))]
    fn kind_or<'order>(&'order self, standard: &'order str) -> &'order str { self.kind.as_ref().map_or(standard, |kind| kind.name.as_str()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrentDisk<'input> {
    pub id: &'input str,
    pub bytes: u64,
}

// --- [OFFERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "Offering")]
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
    pub estimate: Partial<Price>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String> = Vec::new(),
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(description = "What of the catalog could not be read, such as where the size is sold.")]
    pub gaps: Vec<Gap> = Vec::new(),
    pub limits: Partial<Quota> = Partial { items: Vec::new(), gaps: BTreeSet::new() },
}

impl Offer {
    pub fn is_read(&self) -> bool { self.estimate.is_read() && self.limits.is_read() }
    pub fn is_unavailable(&self) -> bool { !self.locations.is_empty() && self.locations.iter().all(|place| place.availability == Availability::Unavailable) }
}

impl fmt::Display for Offer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts = chain!(
            [self.name.clone(), self.hardware.to_string()],
            (self.free_tier_eligible == Some(true)).then(|| "eligible SKU for the free tier".to_owned()),
            self.host_resources.iter().map(ToString::to_string),
            self.notes.iter().map(|note| format!("note: {note}")),
            self.gaps.iter().map(ToString::to_string),
            [self.storage.map_or_else(|| "storage unreported".to_owned(), |storage| storage.to_string())],
            self.locations.iter().map(ToString::to_string).pad_using(1, |_| "no locations reported".to_owned()),
            [self.estimate.to_string(), self.limits.to_string()].into_iter().filter(|part| !part.is_empty()),
        );
        write!(formatter, "{}", parts.format(", "))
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
#[display("responding host has {hardware}, with {} memory in use at {observed}", ByteSize::b(*used_memory_bytes))]
pub struct HostResources {
    #[serde(flatten)]
    pub hardware: Hardware,
    pub used_memory_bytes: u64,
    #[schemars(with = "String")]
    pub observed: Timestamp,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn boot_disk(provider: Provider, bytes: Option<NonZero<u64>>, kind: Option<DiskKind>) -> Result<Order<'static>, ProviderError> {
    const UNSIZED: Refusal = Refusal::Unsupported("it takes the size of its image, which is not known. Give it a size to know its price");
    bytes.map(|bytes| Order::Disk(DiskOrder { bytes, kind, .. })).ok_or_else(|| provider.refuse("the boot disk", UNSIZED))
}
