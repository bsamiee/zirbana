use core::{fmt, num::NonZero};
use std::collections::BTreeSet;
#[cfg(any(feature = "aws", feature = "digitalocean", feature = "google", feature = "hostinger", feature = "incus"))]
use std::error::Report;

use async_trait::async_trait;
use bytesize::ByteSize;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_costs::prices::{Charge, Price};

use crate::{disks::DiskKind, hardware::Hardware, machines::Size, quotas::Allowance};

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
        let found = self.provider().unique(size, self.offers(Some(size), at).await?)?;
        found.ok_or_else(|| self.provider().refuse(size, Refusal::Unsupported("the catalog lists no such size")))
    }

    async fn storage_prices(&self, _: Option<&str>, _: NonZero<u64>, _: Timestamp) -> Result<Vec<Price>, ProviderError> { Ok(Vec::new()) }

    async fn disk_price(&self, kind: Option<&DiskKind>, bytes: NonZero<u64>, at: Timestamp) -> Result<Option<Price>, ProviderError> {
        match kind {
            Some(kind) if kind.has_rates() => Ok(None),
            _ => {
                let prices = self.storage_prices(kind.map(|kind| kind.name.as_str()), bytes, at).await?;
                Ok(prices.into_iter().filter(|price| price.charge == Charge::Usage).exactly_one().ok().and_then(|price| price.of_bytes(bytes)))
            }
        }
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
    pub prices: Vec<Price> = Vec::new(),
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String> = Vec::new(),
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub price_warnings: Vec<String> = Vec::new(),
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
        let parts = parts.chain(self.prices.iter().map(ToString::to_string)).chain(unreported(self.prices.is_empty(), "pricing unreported"));
        write!(formatter, "{}", parts.chain(self.price_warnings.iter().map(|reason| format!("pricing: {reason}"))).format(", "))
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

#[cfg(any(feature = "aws", feature = "digitalocean", feature = "google", feature = "hostinger", feature = "incus"))]
fn notes<'error>(failures: impl IntoIterator<Item = Option<&'error ProviderError>>) -> Vec<String> { failures.into_iter().flatten().map(|error| Report::new(error).to_string()).collect() }
