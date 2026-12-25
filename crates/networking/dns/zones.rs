use core::fmt;
use core::future::ready;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use hickory_resolver::proto::rr::rdata::NS;
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::Refusal;
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use zirbana_accounts::Submission;
use zirbana_accounts::{Discovery, Fixed, Lookup, Observation, Operation, Provider, ProviderError, Resource, Standing, Supplier};

use crate::changes::{Capabilities, Record, RecordChange};
use crate::delegation::{delegation, name_servers, resolver};
use crate::errors::DnsError;
use crate::propagation::deadline;
use crate::records::{RecordKey, RecordSet, Ttl, absolute};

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
    pub account: Option<String>,
    pub status: Option<String>,
    pub visibility: Option<Visibility>,
    pub name_servers: BTreeSet<String>,
}

impl Resource for Zone {
    type Change<'input> = Fixed;
    type Request<'input> = &'input str;

    fn compare(_: &Observation<Self>, _: &Fixed, _: Provider) -> Standing { Standing::Settled }
}

impl Zone {
    pub(crate) fn new(domain: &str, provider: Option<Provider>, name_servers: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let bare = |name: &str| name.trim_end_matches('.').to_ascii_lowercase();
        let name_servers = name_servers.into_iter().map(|name| bare(name.as_ref())).filter(|name| !name.is_empty()).collect();
        Self { domain: bare(domain), provider, account: None, status: None, visibility: Some(Visibility::Public), name_servers }
    }

    #[must_use]
    pub fn serves(&self, domain: &str) -> bool { self.domain.eq_ignore_ascii_case(domain.trim_end_matches('.')) }

    pub fn delegation(&self, ttl: Ttl) -> Result<RecordSet, DnsError> {
        let servers = self.name_servers.iter().map(|server| absolute(server).map(|name| RData::NS(NS(name)))).collect::<Result<Vec<_>, _>>()?;
        RecordSet::new(self.apex()?, ttl, servers)
    }

    pub(crate) fn apex(&self) -> Result<Name, DnsError> { absolute(&self.domain) }

    pub(crate) fn holding(&self, key: &RecordKey) -> Result<Name, DnsError> {
        let apex = self.apex()?;
        if apex.zone_of(&key.name) { Ok(apex) } else { Err(DnsError::refused(key, "it is outside the selected zone")) }
    }
}

impl fmt::Display for Zone {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.provider {
            None => write!(line, "{} through external DNS", self.domain),
            Some(provider) => write!(line, "{} through {provider}", self.domain),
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

#[async_trait]
pub trait ZoneProvider: Supplier<Zone> {
    fn capabilities(&self) -> Capabilities;

    fn serving<'zones>(&'zones self, domain: &'zones str) -> Discovery<'zones, Zone>;

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError>;

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], owner: Uuid) -> Result<Vec<Operation>, DnsError>;
}

// --- [CLIENTS]

#[derive(Debug, Clone)]
pub struct ZoneClient {
    pub(crate) zone: Observation<Zone>,
    pub(crate) provider: Option<Arc<dyn ZoneProvider>>,
}

impl ZoneClient {
    pub async fn open(provider: Arc<dyn ZoneProvider>, domain: &str, id: Option<&str>) -> Result<Self, DnsError> {
        let found = match id {
            Some(id) => provider.find(Lookup::Id(id)).await?,
            None => public(&*provider, domain).await?,
        };
        let zone = found.filter(|found| found.observed.serves(domain)).ok_or_else(|| DnsError::refused(domain, "the selected account has no zone for it"))?;
        Ok(Self { zone, provider: Some(provider) })
    }

    pub async fn external(domain: &str) -> Result<Self, DnsError> {
        let zone = Zone { visibility: None, ..Zone::new(domain, None, name_servers(&absolute(domain)?).await?) };
        Ok(Self { zone: Observation::new(domain, domain, None, true, zone), provider: None })
    }

    #[must_use]
    pub const fn zone(&self) -> &Observation<Zone> { &self.zone }

    #[must_use]
    pub fn is(&self, zone: &Observation<Zone>) -> bool {
        let place = |held: &Observation<Zone>| (held.identity.clone(), held.observed.provider, held.observed.account.clone(), held.observed.visibility);
        self.zone.observed.serves(&zone.observed.domain) && place(&self.zone) == place(zone)
    }

    #[must_use]
    pub fn chooses_ttl(&self) -> bool { self.provider.as_ref().is_none_or(|provider| provider.capabilities().proxies) }

    pub async fn records(&self, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let shares_name = |key: &RecordKey, wanted: &RecordKey| key.name == wanted.name && (key == wanted || [key.kind, wanted.kind].contains(&RecordType::CNAME));
        let is_relevant = |row: &Observation<Record>| keys.is_none_or(|keys| keys.iter().any(|wanted| shares_name(&row.observed.key, wanted)));
        Ok(self.managed()?.records(&self.zone, keys).await?.into_iter().filter(is_relevant).collect())
    }

    pub async fn other_records(&self, known: &BTreeSet<RecordKey>) -> Result<BTreeSet<RecordKey>, DnsError> {
        let apex = self.zone.observed.apex()?;
        let is_own = |key: &RecordKey| key.name == apex && matches!(key.kind, RecordType::NS | RecordType::SOA);
        Ok(self.records(None).await?.into_iter().map(|row| row.observed.key).filter(|key| !is_own(key) && !known.contains(key)).collect())
    }

    pub fn managed(&self) -> Result<&dyn ZoneProvider, DnsError> {
        self.provider.as_deref().ok_or_else(|| DnsError::refused(&self.zone.observed.domain, "its records are managed outside the selected providers"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn public(provider: &dyn ZoneProvider, domain: &str) -> Result<Option<Observation<Zone>>, ProviderError> {
    let public = provider.serving(domain).try_filter(|found| ready(found.observed.serves(domain) && found.observed.visibility != Some(Visibility::Private)));
    provider.provider().unique(domain, public.try_collect::<Vec<_>>().await?)
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
async fn made(provider: &dyn ZoneProvider, domain: &str, owner: Uuid) -> Result<Option<Submission>, ProviderError> {
    match public(provider, domain).await? {
        Some(found) if !found.is_owned_by(owner) => Err(provider.provider().refuse(domain, Refusal::State("the account already has a zone for it"))),
        found => Ok(found.map(|found| Submission::new(found.identity.id, None))),
    }
}

#[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
async fn unused(provider: &dyn ZoneProvider, found: &Observation<Zone>) -> Result<(), ProviderError> {
    let unread = |error| if let DnsError::Provider(source) = error { source } else { ProviderError::sdk(provider.provider(), "read what uses the zone")(error) };
    let (zone, apex) = (&found.observed, found.observed.apex().map_err(unread)?);
    let is_delegated = zone.visibility != Some(Visibility::Private) && {
        let resolver = resolver().map_err(unread)?;
        let limit = resolver.options().timeout.saturating_mul(resolver.options().attempts.try_into().unwrap_or(u32::MAX));
        let (delegated, _) = delegation(resolver, &apex, deadline(limit).map_err(unread)?).await.map_err(ProviderError::sdk(provider.provider(), "read the delegation of the zone"))?;
        delegated.iter().any(|server| zone.name_servers.contains(server.to_ascii().trim_end_matches('.')))
    };
    let is_own = |key: &RecordKey| key.name == apex && matches!(key.kind, RecordType::NS | RecordType::SOA);
    match provider.records(found, None).await.map_err(unread)? {
        _ if is_delegated => Err("its parent zone still delegates to it"),
        records if !records.iter().all(|record| is_own(&record.observed.key)) => Err("it still holds records"),
        _ => Ok(()),
    }
    .map_err(|reason| provider.provider().refuse(&zone.domain, Refusal::State(reason)))
}
