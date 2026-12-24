use core::fmt;
use core::future::ready;
use core::ops::Deref;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use hickory_resolver::proto::rr::rdata::NS;
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Lookup, Observation, Operation, Progress, Provider, ProviderError, Recorded, Refusal, Resource, Standing, Submission, Supplier};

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
pub trait ZoneProvider: Supplier<Zone> {
    fn capabilities(&self) -> Capabilities;

    async fn serving(&self, domain: &str) -> Result<Option<Observation<Zone>>, ProviderError> {
        let public = self.list().try_filter(|found| ready(found.observed.serves(domain) && found.observed.visibility != Some(Visibility::Private)));
        self.provider().unique(domain, public.try_collect::<Vec<_>>().await?)
    }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError>;

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], owner: Uuid) -> Result<Vec<Operation>, DnsError>;
}

#[derive(Debug, Clone)]
pub struct Zones(Arc<dyn ZoneProvider>);

impl<P: ZoneProvider + 'static> From<P> for Zones {
    fn from(provider: P) -> Self { Self(Arc::new(provider)) }
}

impl Deref for Zones {
    type Target = dyn Supplier<Zone>;

    fn deref(&self) -> &Self::Target { &*self.0 }
}

impl Zones {
    pub async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        let own = |found: &Observation<Zone>| found.is_owned_by(owner).then(|| Submission::new(&found.identity.id, None));
        match self.0.serving(domain).await? {
            Some(found) => own(&found).ok_or_else(|| self.provider().refuse(domain, Refusal::State("the account already has a zone for it"))),
            None => match self.0.create(domain, owner).await {
                Err(error) => self.0.serving(domain).await.ok().flatten().and_then(|found| own(&found)).ok_or(error),
                created => created,
            },
        }
    }

    pub async fn open(&self, domain: &str, id: Option<&str>) -> Result<ZoneClient, DnsError> {
        let found = match id {
            Some(id) => self.read(Lookup::Id(id)).await?,
            None => self.0.serving(domain).await?,
        };
        let zone = found.filter(|found| found.observed.serves(domain)).ok_or_else(|| DnsError::refused(domain, "the selected account has no zone for it"))?;
        Ok(ZoneClient { zone, provider: Some(Arc::clone(&self.0)) })
    }

    pub async fn remove(&self, held: &Recorded, request: Uuid, within: Duration) -> Result<Submission, DnsError> {
        let Some(found) = self.read(Lookup::Id(&held.identity.id)).await? else { return Ok(Submission { id: None, operation: None }) };
        let apex = found.observed.apex()?;
        if found.observed.visibility != Some(Visibility::Private) {
            let (delegated, _) = delegation(resolver()?, &apex, deadline(within)?).await.map_err(DnsError::protocol("read the delegation of the zone"))?;
            let is_delegated = delegated.iter().any(|server| found.observed.name_servers.contains(server.to_ascii().trim_end_matches('.')));
            (!is_delegated).ok_or_else(|| self.provider().refuse(&found.observed.domain, Refusal::State("its parent zone still delegates to it")))?;
        }
        let is_own = |key: &RecordKey| key.name == apex && matches!(key.kind, RecordType::NS | RecordType::SOA);
        let holds = self.0.records(&found, None).await?.into_iter().any(|record| !is_own(&record.observed.key));
        (!holds).ok_or_else(|| self.provider().refuse(&found.observed.domain, Refusal::State("it still holds records")))?;
        Ok((**self).remove(held, request).await?)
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

    pub async fn records(&self) -> Result<Vec<Observation<Record>>, DnsError> { self.managed()?.records(&self.zone, None).await }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, DnsError> { Ok(self.managed()?.status(operation).await?) }

    pub(crate) fn managed(&self) -> Result<&dyn ZoneProvider, DnsError> {
        self.provider.as_deref().ok_or_else(|| DnsError::refused(&self.zone.observed.domain, "its records are managed outside the selected providers"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
pub(crate) fn named(domain: &str, provider: Provider, zone: Observation<Zone>) -> Result<Submission, ProviderError> {
    let answered =
        zone.observed.serves(domain).ok_or_else(|| provider.refuse(format_args!("zone {} in place of {domain}", zone.observed.domain), "the account answered with another zone").unconfirmed());
    answered.map(|()| Submission::new(zone.identity.id, None))
}
