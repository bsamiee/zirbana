use core::fmt::{self, Debug};
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use hickory_resolver::proto::rr::Name;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Operation, Progress, Provider};

use crate::changes::{Capabilities, ObservedRecord, RecordChange};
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

// --- [ZONES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Private,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Zone {
    pub domain: String,
    pub provider: Option<Provider>,
    pub id: String,
    pub account: Option<String>,
    pub status: Option<String>,
    pub visibility: Option<Visibility>,
    pub name_servers: BTreeSet<String>,
}

impl Zone {
    pub(crate) fn new(domain: &str, provider: Option<Provider>, id: String, name_servers: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let name_servers = name_servers.into_iter().map(|name| name.as_ref().trim_end_matches('.').to_ascii_lowercase()).filter(|name| !name.is_empty()).collect();
        Self { domain: domain.to_owned(), provider, id, account: None, status: None, visibility: Some(Visibility::Public), name_servers }
    }

    pub(crate) fn apex(&self) -> Result<Name, DnsError> { absolute(&self.domain) }

    pub(crate) fn holding(&self, key: &RecordKey) -> Result<Name, DnsError> {
        let apex = self.apex()?;
        if apex.zone_of(&key.name) { Ok(apex) } else { Err(DnsError::refused(key, "it is outside the selected zone")) }
    }

    #[must_use]
    pub fn is_same(&self, other: &Self) -> bool {
        self.domain.eq_ignore_ascii_case(&other.domain) && (self.provider, &self.id, &self.account, self.visibility) == (other.provider, &other.id, &other.account, other.visibility)
    }
}

impl fmt::Display for Zone {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.provider {
            None => write!(line, "{} through external DNS", self.domain),
            Some(provider) => write!(line, "{} through {provider} zone {}", self.domain, self.id),
        }?;
        self.account.iter().try_for_each(|account| write!(line, " in account {account}"))?;
        self.status.iter().try_for_each(|status| write!(line, " ({status})"))?;
        self.visibility.iter().try_for_each(|visibility| write!(line, ", {visibility}"))?;
        match self.name_servers.first() {
            None => line.write_str(", no nameservers returned"),
            Some(_) => write!(line, ", nameservers {}", self.name_servers.iter().format(", ")),
        }
    }
}

// --- [PROVIDERS]

#[async_trait(?Send)]
pub trait ZoneProvider: Debug + Send + Sync {
    fn capabilities(&self) -> Capabilities;
    async fn read(&self, domain: &str) -> Result<Option<(Zone, Option<Uuid>)>, DnsError>;
    async fn create(&self, domain: &str, request: Uuid) -> Result<(Zone, Option<Operation>), DnsError>;
    async fn records(&self, zone: &Zone, keys: &BTreeSet<RecordKey>) -> Result<Vec<ObservedRecord>, DnsError>;
    async fn change(&self, zone: &Zone, changes: &[RecordChange], held: &[ObservedRecord], owner: &str) -> Result<Vec<Operation>, DnsError>;
    async fn status(&self, _: &Zone, _: &Operation) -> Result<Progress, DnsError> { Ok(Progress::Finished) }
}

#[derive(Debug, Clone)]
pub struct Zones(Arc<dyn ZoneProvider>);

impl<P: ZoneProvider + 'static> From<P> for Zones {
    fn from(provider: P) -> Self { Self(Arc::new(provider)) }
}

impl Zones {
    pub async fn read(&self, domain: &str) -> Result<Option<(Zone, Option<Uuid>)>, DnsError> { self.0.read(domain).await }

    pub async fn create(&self, domain: &str, request: Uuid) -> Result<(Zone, Option<Operation>), DnsError> {
        match self.read(domain).await? {
            Some((zone, Some(made))) if made == request => Ok((zone, None)),
            Some(_) => Err(DnsError::refused(domain, "the account already has its zone")),
            None => match self.0.create(domain, request).await {
                Err(error) => match self.read(domain).await {
                    Ok(Some((zone, Some(made)))) if made == request => Ok((zone, None)),
                    _ => Err(error),
                },
                created => created,
            },
        }
    }

    pub async fn open(&self, domain: &str) -> Result<ZoneClient, DnsError> {
        let (zone, _) = self.read(domain).await?.ok_or_else(|| DnsError::refused(domain, "the selected account has no zone for it"))?;
        Ok(ZoneClient { zone, provider: Arc::clone(&self.0) })
    }
}

#[derive(Debug, Clone)]
pub struct ZoneClient {
    pub(crate) zone: Zone,
    pub(crate) provider: Arc<dyn ZoneProvider>,
}

impl ZoneClient {
    #[must_use]
    pub const fn zone(&self) -> &Zone { &self.zone }
}

// --- [EXTERNAL]

#[derive(Debug, Clone, Copy)]
pub struct External;

#[async_trait(?Send)]
impl ZoneProvider for External {
    fn capabilities(&self) -> Capabilities { Capabilities::default() }

    async fn read(&self, domain: &str) -> Result<Option<(Zone, Option<Uuid>)>, DnsError> {
        let zone = Zone::new(domain, None, domain.to_owned(), name_servers(&absolute(domain)?).await?);
        Ok(Some((Zone { visibility: None, ..zone }, None)))
    }

    async fn create(&self, domain: &str, _: Uuid) -> Result<(Zone, Option<Operation>), DnsError> { Err(unmanaged(domain)) }

    async fn records(&self, zone: &Zone, _: &BTreeSet<RecordKey>) -> Result<Vec<ObservedRecord>, DnsError> { Err(unmanaged(&zone.domain)) }

    async fn change(&self, zone: &Zone, _: &[RecordChange], _: &[ObservedRecord], _: &str) -> Result<Vec<Operation>, DnsError> { Err(unmanaged(&zone.domain)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unmanaged(domain: &str) -> DnsError { DnsError::refused(domain, "its records are managed outside the selected providers") }

#[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
pub(crate) fn named(domain: &str, provider: Provider, actual: &str) -> Result<(), zirbana_accounts::ProviderError> {
    let matches = actual.trim_end_matches('.').eq_ignore_ascii_case(domain);
    matches.ok_or_else(|| zirbana_accounts::ProviderError::configuration(provider, format_args!("zone {actual} in place of {domain}"), "the account answered with another zone"))
}
