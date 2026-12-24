use core::fmt;
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::stream::BoxStream;
use jiff::Timestamp;
use serde::Serialize;
use zirbana_accounts::{Provider, ProviderError, Refusal, Scope};
use zirbana_costs::prices::Price;

use crate::hardware::Hardware;
use crate::machines::Size;
use crate::quotas::Quota;
use crate::reservations::Reservation;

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
pub trait Catalog: Scope {
    fn offers(&self, at: Timestamp) -> BoxStream<'_, Result<Offer, ProviderError>>;

    async fn offer(&self, size: &Size, at: Timestamp) -> Result<Offer, ProviderError>;

    async fn quotas(&self, size: &Size, at: Timestamp) -> Result<(Vec<Quota>, Vec<String>), ProviderError>;

    async fn reservations(&self, _: &Size, _: Timestamp) -> Result<Vec<Reservation>, ProviderError> { Ok(Vec::new()) }

    async fn storage_prices(&self, kind: Option<&str>, _: Timestamp) -> Result<Vec<Price>, ProviderError> {
        Err(self.provider().refuse(kind.unwrap_or("a disk"), Refusal::Unsupported("the provider's catalog has no rate per GiB")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    pub provider: Provider,
    pub name: String,
    #[serde(flatten)]
    pub hardware: Hardware,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_tier_eligible: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_resources: Option<HostResources>,
    pub storage: Option<Storage>,
    pub locations: BTreeSet<Location>,
    pub prices: Vec<Price>,
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub price_warnings: Vec<String>,
}

impl Offer {
    #[must_use]
    pub fn new(provider: Provider, name: String) -> Self {
        Self {
            provider,
            name,
            hardware: Hardware::default(),
            free_tier_eligible: None,
            host_resources: None,
            storage: None,
            locations: BTreeSet::new(),
            prices: Vec::new(),
            warnings: Vec::new(),
            price_warnings: Vec::new(),
        }
    }

    #[must_use]
    pub fn is_unavailable(&self) -> bool { !self.locations.is_empty() && self.locations.iter().all(|location| location.availability == Availability::Unavailable) }
}

impl fmt::Display for Offer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}, {}", self.name, self.hardware)?;
        if self.free_tier_eligible == Some(true) {
            formatter.write_str(", eligible SKU for the free tier")?;
        }
        self.host_resources.iter().try_for_each(|host| {
            write!(formatter, ", responding host {} has {} CPU threads", host.architecture, host.cpu_threads)?;
            host.gpus.iter().try_for_each(|gpus| write!(formatter, ", {gpus} GPUs"))?;
            write!(formatter, " and {} of {} memory in use at {}", ByteSize::b(host.used_memory_bytes).display().iec(), ByteSize::b(host.memory_bytes).display().iec(), host.observed)
        })?;
        self.warnings.iter().try_for_each(|reason| write!(formatter, ", unknown: {reason}"))?;
        match self.storage {
            Some(Storage::Included(bytes)) => write!(formatter, ", {} included storage", ByteSize::b(bytes).display().iec()),
            Some(Storage::Local(bytes)) => write!(formatter, ", {} local storage", ByteSize::b(bytes).display().iec()),
            Some(Storage::AttachmentLimit { total_bytes, devices }) => {
                write!(formatter, ", up to {} attached storage", ByteSize::b(total_bytes).display().iec())?;
                devices.iter().try_for_each(|devices| write!(formatter, " across {devices} disks"))
            }
            None => formatter.write_str(", storage unreported"),
        }?;
        if self.locations.is_empty() {
            formatter.write_str(", no locations reported")?;
        }
        self.locations.iter().try_for_each(|location| {
            match &location.kind {
                LocationKind::Region => write!(formatter, ", region {}", location.id),
                LocationKind::Zone { region: Some(region) } => write!(formatter, ", zone {region}/{}", location.id),
                LocationKind::Zone { region: None } => write!(formatter, ", zone {}", location.id),
                LocationKind::DataCenter { country: Some(country) } => write!(formatter, ", data center {} ({country})", location.id),
                LocationKind::DataCenter { country: None } => write!(formatter, ", data center {}", location.id),
                LocationKind::Project => write!(formatter, ", project {}", location.id),
            }?;
            write!(formatter, " {}", location.availability)
        })?;
        match self.prices.as_slice() {
            [] => formatter.write_str(", pricing unreported"),
            prices => prices.iter().try_for_each(|price| write!(formatter, ", {price}")),
        }?;
        self.price_warnings.iter().try_for_each(|reason| write!(formatter, ", pricing: {reason}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Location {
    #[serde(flatten)]
    pub kind: LocationKind,
    pub id: String,
    pub availability: Availability,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum LocationKind {
    Region,
    Zone { region: Option<String> },
    DataCenter { country: Option<String> },
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Availability {
    #[display("offered")]
    Offered,
    #[display("availability unknown")]
    Unknown,
    #[display("unavailable")]
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Storage {
    Included(u64),
    Local(u64),
    AttachmentLimit { total_bytes: u64, devices: Option<u32> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostResources {
    pub architecture: String,
    pub cpu_threads: u64,
    pub gpus: Option<u32>,
    pub memory_bytes: u64,
    pub used_memory_bytes: u64,
    pub observed: Timestamp,
}
