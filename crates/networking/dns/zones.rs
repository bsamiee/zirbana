use core::fmt;
use std::collections::BTreeSet;

use hickory_resolver::proto::rr::Name;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[cfg(feature = "reconciliation")]
use zirbana_accounts::{Progress, Provider, ProviderError};

#[cfg(feature = "reconciliation")]
use crate::changes::{Capabilities, ChangeId, Concurrency, ObservedRecord, RecordPlan, RecordProvider};
use crate::delegation::name_servers;
use crate::errors::DnsError;
use crate::records::{RecordKey, absolute};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "azure")]
pub mod azure_dns;
#[cfg(feature = "google")]
pub mod cloud_dns;
#[cfg(feature = "cloudflare")]
pub mod cloudflare;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "aws")]
pub mod route53;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MODEL]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(tag = "provider", rename_all = "kebab-case")]
pub enum ZoneIdentity {
    #[display("external DNS")]
    External,
    #[display("Azure DNS resource {resource}")]
    AzureDns { resource: String },
    #[display("Cloud DNS zone {zone} in project {project}")]
    CloudDns {
        project: String,
        zone: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
    },
    #[display("Cloudflare zone {zone} in account {account} ({status})")]
    Cloudflare { account: String, zone: String, status: String },
    #[display("DigitalOcean")]
    Digitalocean,
    #[display("Route 53 hosted zone {zone}")]
    Route53 { zone: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Private,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Zone {
    pub domain: String,
    #[serde(flatten)]
    pub identity: ZoneIdentity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<Visibility>,
    pub name_servers: BTreeSet<String>,
}

impl Zone {
    pub(crate) fn new(domain: &str, identity: ZoneIdentity, visibility: Option<Visibility>, name_servers: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let name_servers = name_servers.into_iter().map(|name| name.as_ref().trim_end_matches('.').to_ascii_lowercase()).filter(|name| !name.is_empty()).collect();
        Self { domain: domain.to_owned(), identity, visibility, name_servers }
    }

    pub(crate) fn apex(&self) -> Result<Name, DnsError> { absolute(&self.domain).map(|name| name.to_lowercase()).map_err(DnsError::protocol("read the zone name")) }

    pub(crate) fn holding(&self, key: &RecordKey) -> Result<Name, DnsError> {
        let apex = self.apex()?;
        if apex.zone_of(&key.name) { Ok(apex) } else { Err(DnsError::refused(key, "it is outside the selected zone")) }
    }

    #[must_use]
    pub fn is_same(&self, other: &Self) -> bool {
        self.domain.eq_ignore_ascii_case(&other.domain)
            && self.visibility == other.visibility
            && match (&self.identity, &other.identity) {
                (ZoneIdentity::Cloudflare { account, zone, .. }, ZoneIdentity::Cloudflare { account: found_account, zone: found_zone, .. }) => (account, zone) == (found_account, found_zone),
                (ZoneIdentity::AzureDns { resource }, ZoneIdentity::AzureDns { resource: found_resource }) => resource.eq_ignore_ascii_case(found_resource),
                _ => self.identity == other.identity,
            }
    }
}

impl fmt::Display for Zone {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} through {}", self.domain, self.identity)?;
        self.visibility.into_iter().try_for_each(|visibility| write!(formatter, ", {visibility}"))?;
        match self.name_servers.first() {
            None => formatter.write_str(", no nameservers returned"),
            Some(_) => write!(formatter, ", nameservers {}", self.name_servers.iter().format(", ")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundZone {
    pub zone: Zone,
    pub request: Option<Uuid>,
}

#[cfg(feature = "reconciliation")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedZone {
    pub zone: Zone,
    pub change: Option<ChangeId>,
}

// --- [PROVIDERS]

#[cfg(feature = "reconciliation")]
pub(crate) trait ZoneProvider {
    type Records: RecordProvider;

    async fn read(&self, domain: &str) -> Result<Option<FoundZone>, DnsError>;
    async fn create(&self, domain: &str, request: Uuid) -> Result<CreatedZone, DnsError>;
    async fn open(&self, domain: &str) -> Result<(Zone, Self::Records), DnsError>;
}

macro_rules! providers {
    ($($feature:literal $variant:ident $module:ident),+ $(,)?) => {
        #[derive(Debug, Clone)]
        #[non_exhaustive]
        pub enum Zones {
            External,
            $(#[cfg(feature = $feature)] $variant($module::Zones),)+
        }

        impl Zones {
            pub async fn read(&self, domain: &str) -> Result<Option<FoundZone>, DnsError> {
                match self {
                    Self::External => external(domain).await.map(|zone| Some(FoundZone { zone, request: None })),
                    $(#[cfg(feature = $feature)] Self::$variant(zones) => zones.read(domain).await,)+
                }
            }

            pub async fn open(&self, domain: &str) -> Result<ZoneClient, DnsError> {
                match self {
                    Self::External => external(domain).await.map(|zone| ZoneClient {
                        zone,
                        #[cfg(feature = "reconciliation")]
                        records: Records::External(domain.to_owned()),
                    }),
                    $(#[cfg(feature = $feature)] Self::$variant(zones) => zones.open(domain).await.map(|(zone, records)| ZoneClient { zone, records: Records::$variant(records) }),)+
                }
            }

            #[cfg(feature = "reconciliation")]
            async fn submit(&self, domain: &str, request: Uuid) -> Result<CreatedZone, DnsError> {
                match self {
                    Self::External => Err(external_zone(domain)),
                    $(#[cfg(feature = $feature)] Self::$variant(zones) => zones.create(domain, request).await,)+
                }
            }
        }

        #[cfg(feature = "reconciliation")]
        pub(crate) enum Records {
            External(String),
            $(#[cfg(feature = $feature)] $variant($module::Records),)+
        }

        #[cfg(feature = "reconciliation")]
        impl Records {
            pub(crate) const fn capabilities(&self) -> Capabilities {
                match self {
                    Self::External(_) => Capabilities { concurrency: Concurrency::ReadBeforeRecord, proxies: false, marks_records: false, unsupported: &[] },
                    $(#[cfg(feature = $feature)] Self::$variant(_) => <$module::Records as RecordProvider>::CAPABILITIES,)+
                }
            }

            pub(crate) async fn observe(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<ObservedRecord>, DnsError> {
                match self {
                    Self::External(domain) => Err(external_zone(domain)),
                    $(#[cfg(feature = $feature)] Self::$variant(records) => records.observe(keys).await,)+
                }
            }

            pub(crate) async fn apply(&self, plan: &RecordPlan) -> Result<Vec<ChangeId>, DnsError> {
                match self {
                    Self::External(domain) => Err(external_zone(domain)),
                    $(#[cfg(feature = $feature)] Self::$variant(records) => records.apply(plan).await,)+
                }
            }

            pub(crate) async fn status(&self, change: &ChangeId) -> Result<Progress, DnsError> {
                match self {
                    Self::External(_) => Ok(Progress::Expired),
                    $(#[cfg(feature = $feature)] Self::$variant(records) => records.status(change).await,)+
                }
            }
        }
    };
}

providers! {
    "azure" AzureDns azure_dns,
    "google" CloudDns cloud_dns,
    "cloudflare" Cloudflare cloudflare,
    "digitalocean" Digitalocean digitalocean,
    "aws" Route53 route53,
}

pub struct ZoneClient {
    zone: Zone,
    #[cfg(feature = "reconciliation")]
    pub(crate) records: Records,
}

impl ZoneClient {
    #[must_use]
    pub const fn zone(&self) -> &Zone { &self.zone }
}

impl fmt::Debug for ZoneClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("ZoneClient").field("zone", &self.zone).finish_non_exhaustive() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(feature = "reconciliation")]
impl Zones {
    pub async fn create(&self, domain: &str, request: Uuid) -> Result<CreatedZone, DnsError> {
        match self.read(domain).await? {
            Some(FoundZone { zone, request: Some(owner) }) if owner == request => Ok(CreatedZone { zone, change: None }),
            Some(_) => Err(DnsError::OccupiedZone(domain.to_owned())),
            None => match self.submit(domain, request).await {
                Err(error) if !error.rejected() || matches!(error, DnsError::OccupiedZone(_)) => match self.read(domain).await {
                    Ok(Some(FoundZone { zone, request: Some(owner) })) if owner == request => Ok(CreatedZone { zone, change: None }),
                    _ => Err(error),
                },
                outcome => outcome,
            },
        }
    }
}

async fn external(domain: &str) -> Result<Zone, DnsError> {
    let apex = absolute(domain).map_err(DnsError::protocol("read the DNS name"))?;
    name_servers(&apex).await.map(|names| Zone::new(domain, ZoneIdentity::External, None, names))
}

#[cfg(feature = "reconciliation")]
pub(crate) fn named(domain: &str, provider: Provider, actual: &str) -> Result<(), DnsError> {
    actual.trim_end_matches('.').eq_ignore_ascii_case(domain).ok_or_else(|| other_zone(provider, domain, actual))
}

#[cfg(feature = "reconciliation")]
pub(crate) fn other_zone(provider: Provider, expected: &str, actual: &str) -> DnsError {
    ProviderError::configuration(provider, format_args!("zone {actual} in place of {expected}"), "the account answered with another zone").into()
}

#[cfg(feature = "reconciliation")]
fn external_zone(domain: &str) -> DnsError { DnsError::refused(domain, "its records are managed outside the selected providers") }
