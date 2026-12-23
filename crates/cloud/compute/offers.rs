use core::fmt;
use core::time::Duration;
use std::collections::BTreeSet;

use bytesize::ByteSize;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Provider, ProviderError};

use crate::hardware::Hardware;
use crate::machines::Machines;
use crate::quotas::Quota;
use crate::reservations::Reservation;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub(crate) mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "digitalocean")]
pub(crate) mod digitalocean;
#[cfg(feature = "google")]
pub(crate) mod google;
#[cfg(feature = "hostinger")]
pub(crate) mod hostinger;
#[cfg(feature = "incus")]
pub(crate) mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    pub provider: Provider,
    pub name: String,
    #[serde(flatten)]
    pub hardware: Hardware,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_tier_eligible: Option<bool>,
    pub quotas: Vec<Quota>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reservations: Vec<Reservation>,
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
    fn new(provider: Provider, name: String) -> Self {
        Self {
            provider,
            name,
            hardware: Hardware::default(),
            free_tier_eligible: None,
            quotas: Vec::new(),
            reservations: Vec::new(),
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
        self.quotas.iter().try_for_each(|quota| write!(formatter, ", {} ({}) {}/{} in use, {} required", quota.name, quota.scope, quota.used, quota.limit, quota.required))?;
        self.reservations.iter().try_for_each(|held| write!(formatter, ", reservation {} ({}) has {} available in {} at {}", held.id, held.account, held.available, held.zone, held.observed))?;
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
    pub observed: jiff::Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Price {
    pub product: String,
    pub scope: PriceScope,
    pub currency: String,
    pub amount: Decimal,
    pub charge: Charge,
    pub period: Period,
    pub count: u32,
    pub first_amount: Option<Decimal>,
}

impl Price {
    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    const fn public(product: String, currency: String, amount: Decimal, charge: Charge, period: Period) -> Self {
        Self { product, scope: PriceScope::Public, currency, amount, charge, period, count: 1, first_amount: None }
    }

    #[must_use]
    pub fn unit_rate(&self) -> Option<Decimal> {
        let seconds = match (self.charge, self.period) {
            (Charge::Usage, Period::Second) => Duration::from_secs(1),
            (Charge::Usage, Period::Hour) => Duration::from_hours(1),
            (Charge::Usage, Period::Day) => Duration::from_hours(24),
            (Charge::Usage, Period::Week) => Duration::from_hours(7 * 24),
            _ => return None,
        };
        self.amount.checked_div(Decimal::from(self.count) * Decimal::from(seconds.as_secs()))
    }
}

impl fmt::Display for Price {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { product, scope, currency, amount, charge, period, count, first_amount } = self;
        write!(f, "{product} {scope} {amount} {currency} {charge}")?;
        match (period, count) {
            (Period::Once, _) => write!(f, " {period}"),
            (_, 1) => write!(f, " per {period}"),
            _ => write!(f, " per {count} {period}s"),
        }?;
        first_amount.iter().try_for_each(|first_amount| write!(f, " ({first_amount} {currency} for the first term)"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Period {
    Second,
    Hour,
    Day,
    Week,
    Month,
    Year,
    #[serde(rename = "none")]
    #[display("one-time")]
    Once,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Charge {
    #[display("usage rate")]
    Usage,
    #[display("cap")]
    Cap,
    #[display("prepaid")]
    Prepaid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
pub enum PriceScope {
    #[serde(rename = "public-catalog")]
    #[display("public catalog")]
    Public,
    #[serde(rename = "account-catalog")]
    #[display("account catalog")]
    Account,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn read(machines: &Machines, at: jiff::Timestamp) -> Result<Offer, ProviderError> {
    match machines {
        #[cfg(feature = "aws")]
        Machines::Aws(machines) => aws::read(machines, at).await,
        #[cfg(feature = "azure")]
        Machines::Azure(machines) => azure::read(machines, at).await,
        #[cfg(feature = "digitalocean")]
        Machines::Digitalocean(machines) => digitalocean::read(machines, at).await,
        #[cfg(feature = "google")]
        Machines::Google(machines) => google::read(machines, at).await,
        #[cfg(feature = "hostinger")]
        Machines::Hostinger(machines) => hostinger::read(machines, at).await,
        #[cfg(feature = "incus")]
        Machines::Incus(machines) => incus::read(machines, at).await,
    }
}
