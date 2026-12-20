use core::fmt;
use core::time::Duration;
use std::collections::BTreeSet;

use bytesize::ByteSize;
use itertools::Itertools;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use zirbana_document::machine::Capacity;
use zirbana_document::names::VariableName;

use crate::account::{Accounts, Provider};
use crate::error::VendorsError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Availability {
    #[display("offered")]
    Offered,
    #[display("listed, SKU availability unconfirmed")]
    Listed,
    #[display("unavailable")]
    Unavailable,
    #[display("unconfirmed")]
    Unconfirmed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize, derive_more::Display)]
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

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Location {
    Region,
    Zone { region: Option<String> },
    DataCenter { country: Option<String> },
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Storage {
    Included(u64),
    Local(u64),
    AttachmentLimit { total_bytes: u64, devices: Option<u32> },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Place {
    #[serde(flatten)]
    pub location: Location,
    pub id: String,
    pub availability: Availability,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hardware {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vcpus: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpus: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub architectures: Vec<Arch>,
    #[serde(rename = "hardwareError", skip_serializing_if = "Option::is_none")]
    pub read_error: Option<String>,
}

pub(crate) fn architecture(name: &str) -> Arch {
    match name.to_ascii_lowercase().as_str() {
        "x86_64" | "x86-64" | "x64" => Arch::Amd64,
        "aarch64" => Arch::ARM64,
        "i386" | "i686" => Arch::i386,
        "powerpc64le" => Arch::PowerPC64le,
        name => Arch::from(name),
    }
}

impl Hardware {
    pub(super) fn unread(error: &VendorsError) -> Self { Self { read_error: Some(error.to_string()), ..Self::default() } }
}

impl fmt::Display for Hardware {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.vcpus {
            Some(count) => write!(f, "{count} vCPUs"),
            None => f.write_str("vCPUs unreported"),
        }?;
        match self.memory_bytes {
            Some(bytes) => write!(f, ", {} memory", ByteSize::b(bytes).display().iec()),
            None => f.write_str(", memory unreported"),
        }?;
        self.gpus.iter().try_for_each(|gpus| write!(f, ", {gpus} GPUs"))?;
        if !self.architectures.is_empty() {
            write!(f, ", {}", self.architectures.iter().format("/"))?;
        }
        self.read_error.iter().try_for_each(|reason| write!(f, ", hardware unavailable ({reason})"))
    }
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaScope {
    pub account: String,
    pub region: Option<String>,
}

impl fmt::Display for QuotaScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.account)?;
        self.region.iter().try_for_each(|region| write!(f, "/{region}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    pub scope: QuotaScope,
    pub name: String,
    pub used: u64,
    pub limit: u64,
    pub required: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReservedStock {
    pub reservation: String,
    pub account: String,
    pub zone: String,
    pub available: u32,
    pub observed: jiff::Timestamp,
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
pub struct Offering {
    pub provider: Provider,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<VariableName>,
    pub sku: String,
    #[serde(flatten)]
    pub hardware: Hardware,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_free_tier_eligible: Option<bool>,
    pub quotas: Vec<Quota>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reserved_stock: Vec<ReservedStock>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_resources: Option<HostResources>,
    pub unresolved: Vec<String>,
    pub storage: Option<Storage>,
    pub places: BTreeSet<Place>,
    pub prices: Vec<Price>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pricing_unresolved: Vec<String>,
}

impl Offering {
    fn new(provider: Provider, sku: String) -> Self {
        Self {
            provider,
            account: None,
            sku,
            hardware: Hardware::default(),
            catalog_free_tier_eligible: None,
            quotas: Vec::new(),
            reserved_stock: Vec::new(),
            host_resources: None,
            unresolved: Vec::new(),
            storage: None,
            places: BTreeSet::new(),
            prices: Vec::new(),
            pricing_unresolved: Vec::new(),
        }
    }

    #[must_use]
    pub fn unavailable(&self) -> bool { !self.places.is_empty() && self.places.iter().all(|place| place.availability == Availability::Unavailable) }
}

impl fmt::Display for Offering {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}, {}", self.sku, self.hardware)?;
        if self.catalog_free_tier_eligible == Some(true) {
            f.write_str(", eligible SKU for the free tier")?;
        }
        self.quotas.iter().try_for_each(|quota| write!(f, ", {} ({}) {}/{} in use, {} required", quota.name, quota.scope, quota.used, quota.limit, quota.required))?;
        self.reserved_stock
            .iter()
            .try_for_each(|stock| write!(f, ", reservation {} ({}) has {} available in {} at {}", stock.reservation, stock.account, stock.available, stock.zone, stock.observed))?;
        self.host_resources.iter().try_for_each(|host| {
            write!(f, ", responding host {} has {} CPU threads", host.architecture, host.cpu_threads)?;
            host.gpus.iter().try_for_each(|gpus| write!(f, ", {gpus} GPUs"))?;
            write!(
                f,
                " and {} of {} memory in use at {}",
                ByteSize::b(host.used_memory_bytes).display().iec(),
                ByteSize::b(host.memory_bytes).display().iec(),
                host.observed
            )
        })?;
        self.unresolved.iter().try_for_each(|reason| write!(f, ", unknown: {reason}"))?;
        match self.storage {
            Some(Storage::Included(bytes)) => write!(f, ", {} included storage", ByteSize::b(bytes).display().iec()),
            Some(Storage::Local(bytes)) => write!(f, ", {} local storage", ByteSize::b(bytes).display().iec()),
            Some(Storage::AttachmentLimit { total_bytes, devices }) => {
                write!(f, ", up to {} attached storage", ByteSize::b(total_bytes).display().iec())?;
                devices.iter().try_for_each(|devices| write!(f, " across {devices} disks"))
            }
            None => f.write_str(", storage unreported"),
        }?;
        if self.places.is_empty() {
            f.write_str(", no locations reported")?;
        }
        self.places.iter().try_for_each(|place| {
            match &place.location {
                Location::Region => write!(f, ", region {}", place.id),
                Location::Zone { region: Some(region) } => write!(f, ", zone {region}/{}", place.id),
                Location::Zone { region: None } => write!(f, ", zone {}", place.id),
                Location::DataCenter { country: Some(country) } => write!(f, ", data center {} ({country})", place.id),
                Location::DataCenter { country: None } => write!(f, ", data center {}", place.id),
                Location::Project => write!(f, ", project {}", place.id),
            }?;
            write!(f, " {}", place.availability)
        })?;
        match self.prices.as_slice() {
            [] => f.write_str(", pricing unreported"),
            prices => prices.iter().try_for_each(|price| write!(f, ", {price}")),
        }?;
        self.pricing_unresolved.iter().try_for_each(|reason| write!(f, ", pricing: {reason}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn observe(capacity: &Capacity, accounts: &Accounts, at: jiff::Timestamp) -> Result<Option<Offering>, VendorsError> {
    let accounts = accounts.scope(capacity.credential_scope());
    let offered = match capacity {
        Capacity::Ssh(_) => return Ok(None),
        Capacity::Aws(machine) => aws::observe(machine, accounts.aws(&machine.region, capacity).await?, at).await,
        Capacity::Google(machine) => google::observe(machine, accounts.google(capacity).await?, at).await,
        Capacity::Azure(machine) => azure::observe(machine, accounts.azure(capacity).await?, at).await,
        Capacity::Digitalocean(machine) => digitalocean::observe(machine, &accounts.digitalocean(capacity)?).await,
        Capacity::Hostinger(machine) => hostinger::observe(machine, &accounts.hostinger(capacity)?).await,
        Capacity::Incus(machine) => incus::observe(machine, &accounts.incus(machine)?, at).await,
    };
    offered.map(|offering| Some(Offering { account: accounts.prefix().cloned(), ..offering }))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) mod aws;
pub(crate) mod azure;
pub(crate) mod digitalocean;
pub(crate) mod google;
pub(crate) mod hostinger;
pub(crate) mod incus;
