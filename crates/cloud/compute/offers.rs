use core::fmt;
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::ByteSize;
use jiff::Timestamp;
use serde::Serialize;
use zirbana_accounts::{Provider, ProviderError, Refusal, Scope};
use zirbana_costs::prices::Price;

use crate::hardware::Hardware;
use crate::machines::Size;
use crate::quotas::{Quota, Reservation};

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
    async fn offers(&self, size: Option<&Size>, at: Timestamp) -> Result<Vec<Offer>, ProviderError>;

    async fn offer(&self, size: &Size, at: Timestamp) -> Result<Offer, ProviderError> {
        let found = self.provider().unique(size, self.offers(Some(size), at).await?)?;
        found.ok_or_else(|| self.provider().refuse(size, Refusal::Unsupported("the catalog lists no such size")))
    }

    async fn quotas(&self, size: &Size, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError>;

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
    pub free_tier_eligible: Option<bool> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_resources: Option<HostResources> = None,
    pub storage: Option<Storage>,
    pub locations: BTreeSet<Location>,
    pub prices: Vec<Price> = Vec::new(),
    pub warnings: Vec<String> = Vec::new(),
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub price_warnings: Vec<String> = Vec::new(),
}

impl Offer {
    #[must_use]
    pub fn is_unavailable(&self) -> bool { !self.locations.is_empty() && self.locations.iter().all(|location| location.availability == Availability::Unavailable) }
}

impl fmt::Display for Offer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}, {}", self.name, self.hardware)?;
        if self.free_tier_eligible == Some(true) {
            formatter.write_str(", eligible SKU for the free tier")?;
        }
        self.host_resources.iter().try_for_each(|host| write!(formatter, ", {host}"))?;
        self.warnings.iter().try_for_each(|reason| write!(formatter, ", unknown: {reason}"))?;
        match self.storage {
            Some(storage) => write!(formatter, ", {storage}"),
            None => formatter.write_str(", storage unreported"),
        }?;
        if self.locations.is_empty() {
            formatter.write_str(", no locations reported")?;
        }
        self.locations.iter().try_for_each(|Location { kind, id, availability }| write!(formatter, ", {kind}{id} {availability}"))?;
        if self.prices.is_empty() {
            formatter.write_str(", pricing unreported")?;
        }
        self.prices.iter().try_for_each(|price| write!(formatter, ", {price}"))?;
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Storage {
    #[display("{} included storage", ByteSize::b(*_0).display().iec())]
    Included(u64),
    #[display("{} local storage", ByteSize::b(*_0).display().iec())]
    Local(u64),
    #[display("up to {} attached storage{}", ByteSize::b(*total_bytes).display().iec(), devices.map_or_default(|devices| format!(" across {devices} disks")))]
    AttachmentLimit { total_bytes: u64, devices: Option<u32> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display)]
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
    pub observed: Timestamp,
}
