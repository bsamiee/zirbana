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
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Progress, Provider, ProviderError, Refusal, Replay, Resource, Scope, Standing, Submission, Supplier};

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
    type Change<'input> = ();
    type Request<'input> = &'input str;

    fn compare(_: &Observation<Self>, (): &(), _: Provider) -> Standing { Standing::Settled }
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
pub trait ZoneProvider: Scope {
    fn capabilities(&self) -> Capabilities;

    fn zones<'zones>(&'zones self, domain: Option<&'zones str>) -> Discovery<'zones, Zone>;

    async fn read(&self, id: &str) -> Result<Option<Observation<Zone>>, ProviderError>;

    async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError>;

    fn marks(&self) -> bool { false }

    async fn mark(&self, zone: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        Err(self.provider().refuse(&zone.observed.domain, Refusal::Unsupported("the provider records no owner on it")))
    }

    async fn delete(&self, zone: &Observation<Zone>, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError>;

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], owner: Uuid) -> Result<Vec<Operation>, DnsError>;

    async fn progress(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.status(operation).await }
}

#[derive(Debug, Clone)]
pub struct Zones(Arc<dyn ZoneProvider>);

impl<P: ZoneProvider + 'static> From<P> for Zones {
    fn from(provider: P) -> Self { Self(Arc::new(provider)) }
}

#[async_trait]
impl Scope for Zones {
    fn provider(&self) -> Provider { self.0.provider() }

    fn location(&self) -> &Location { self.0.location() }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.0.account().await }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.0.progress(operation).await }
}

#[async_trait]
impl Supplier<Zone> for Zones {
    fn list(&self) -> Discovery<'_, Zone> { self.0.zones(None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => self.0.read(id).await,
            Lookup::Owner(_) => match lookup.select(self.provider(), self.list()).await? {
                Some(found) => self.0.read(&found.identity.id).await,
                None => Ok(None),
            },
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        let own = |found: Observation<Zone>| found.is_owned_by(owner).then(|| Submission::new(found.identity.id, None));
        match self.serving(domain).await? {
            Some(found) => own(found).ok_or_else(|| self.provider().refuse(domain, Refusal::State("the account already has a zone for it"))),
            None => match self.0.create(domain, owner).await {
                Err(error) => self.serving(domain).await.ok().flatten().and_then(own).ok_or(error),
                created => created,
            },
        }
    }

    fn marks(&self) -> bool { self.0.marks() }

    async fn mark(&self, found: &Observation<Zone>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.0.mark(found, owner).await }

    async fn delete(&self, found: &Observation<Zone>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let in_use = self.use_of(found).await.map_err(|error| match error {
            DnsError::Provider(source) => source,
            error => ProviderError::sdk(self.provider(), "read what uses the zone")(error),
        })?;
        match in_use {
            Some(reason) => Err(self.provider().refuse(&found.observed.domain, Refusal::State(reason))),
            None => self.0.delete(found, request).await,
        }
    }
}

impl Zones {
    pub async fn open(&self, domain: &str, id: Option<&str>) -> Result<ZoneClient, DnsError> {
        let found = match id {
            Some(id) => self.0.read(id).await?,
            None => self.serving(domain).await?,
        };
        let zone = found.filter(|found| found.observed.serves(domain)).ok_or_else(|| DnsError::refused(domain, "the selected account has no zone for it"))?;
        Ok(ZoneClient { zone, provider: Some(Arc::clone(&self.0)) })
    }

    async fn serving(&self, domain: &str) -> Result<Option<Observation<Zone>>, ProviderError> {
        let public = self.0.zones(Some(domain)).try_filter(|found| ready(found.observed.serves(domain) && found.observed.visibility != Some(Visibility::Private)));
        self.provider().unique(domain, public.try_collect::<Vec<_>>().await?)
    }

    async fn use_of(&self, found: &Observation<Zone>) -> Result<Option<&'static str>, DnsError> {
        let (zone, apex) = (&found.observed, found.observed.apex()?);
        if zone.visibility != Some(Visibility::Private) {
            let resolver = resolver()?;
            let limit = resolver.options().timeout.saturating_mul(resolver.options().attempts.try_into().unwrap_or(u32::MAX));
            let (delegated, _) = delegation(resolver, &apex, deadline(limit)?).await.map_err(DnsError::protocol("read the delegation of the zone"))?;
            if delegated.iter().any(|server| zone.name_servers.contains(server.to_ascii().trim_end_matches('.'))) {
                return Ok(Some("its parent zone still delegates to it"));
            }
        }
        let is_own = |key: &RecordKey| key.name == apex && matches!(key.kind, RecordType::NS | RecordType::SOA);
        let records = self.0.records(found, None).await?;
        Ok(records.iter().any(|record| !is_own(&record.observed.key)).then_some("it still holds records"))
    }
}

#[derive(Debug, Clone)]
pub struct ZoneClient {
    pub(crate) zone: Observation<Zone>,
    pub(crate) provider: Option<Arc<dyn ZoneProvider>>,
}

impl ZoneClient {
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

    pub(crate) fn managed(&self) -> Result<&dyn ZoneProvider, DnsError> {
        self.provider.as_deref().ok_or_else(|| DnsError::refused(&self.zone.observed.domain, "its records are managed outside the selected providers"))
    }
}
