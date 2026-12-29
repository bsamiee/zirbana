use core::{fmt, future::ready};
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use futures::TryStreamExt;
use futures::future::{join, join_all};
use hickory_resolver::proto::rr::rdata::NS;
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Comparison, Discovery, Fixed, Lookup, Observation, Operation, Provider, ProviderError, Refusal, Resource, Submission, Supplier};

use crate::changes::{Capabilities, Record, RecordChange};
use crate::delegation::{addresses, delegation, name_servers, resolver};
use crate::records::{RecordKey, RecordSet, Ttl};
use crate::{errors::DnsError, records::presentation::PresentationFormat};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "azure")]
pub mod azure_dns;
#[cfg(feature = "google")]
pub mod cloud_dns;
#[cfg(feature = "cloudflare")]
mod cloudflare;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
mod record_requests;
#[cfg(feature = "aws")]
pub mod route53;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROVIDERS]

#[async_trait]
pub trait ZoneProvider: Supplier<Zone> {
    fn record_capabilities(&self, _: &Zone) -> Capabilities { Capabilities::default() }

    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone>;

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError>;

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], previous: &[Observation<Record>], owner: Uuid) -> Result<Vec<Operation>, DnsError>;
}

// --- [ZONES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Private,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Zone {
    pub domain: String,
    pub provider: Option<Provider>,
    pub account: Option<String>,
    pub status: Option<String>,
    pub plan: Option<String>,
    pub visibility: Option<Visibility>,
    pub name_servers: BTreeSet<String>,
}

impl Resource for Zone {
    type Change<'input> = Fixed;
    type Request<'input> = &'input str;

    fn native_account(&self) -> Option<&str> { self.account.as_deref() }

    fn compare(_: &Observation<Self>, _: &Fixed, _: Provider, (): ()) -> Comparison { Comparison::default() }
}

impl Zone {
    pub(crate) fn new(domain: &str, provider: Option<Provider>, name_servers: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let without_root = |name: &str| name.trim_end_matches('.').to_ascii_lowercase();
        let name_servers = name_servers.into_iter().map(|name| without_root(name.as_ref())).filter(|name| !name.is_empty()).collect();
        Self { domain: without_root(domain), provider, account: None, status: None, plan: None, visibility: Some(Visibility::Public), name_servers }
    }

    #[must_use]
    pub fn serves(&self, domain: &str) -> bool { PresentationFormat::ZONE.absolute(domain).is_ok_and(|name| self.apex().is_ok_and(|apex| apex == name)) }

    pub fn delegation(&self, ttl: Ttl) -> Result<RecordSet, DnsError> { RecordSet::new(self.apex()?, ttl, self.servers()?.into_iter().map(|server| RData::NS(NS(server)))) }

    pub async fn is_delegated(&self) -> Result<bool, DnsError> {
        let (resolver, unread) = (resolver()?, DnsError::protocol("read the delegation of the zone"));
        let delegated = delegation(&resolver, &self.apex()?).await.map_err(&unread)?;
        let own = if delegated.is_empty() { BTreeSet::new() } else { self.servers()? };
        if own.iter().any(|server| delegated.contains_key(server)) {
            return Ok(true);
        }
        let listed = join_all(own.iter().map(|server| addresses(&resolver, server))).await;
        let [listed, serving] = [listed, delegated.into_values().collect()].map(|found| found.into_iter().flatten_ok().collect::<Result<BTreeSet<_>, _>>());
        Ok(!listed.map_err(&unread)?.is_disjoint(&serving.map_err(&unread)?))
    }

    fn servers(&self) -> Result<BTreeSet<Name>, DnsError> {
        (!self.name_servers.is_empty()).ok_or_else(|| DnsError::refused(&self.domain, "its provider lists no name servers for it"))?;
        self.name_servers.iter().map(|server| PresentationFormat::ZONE.absolute(server)).collect()
    }

    pub fn require_public(&self) -> Result<(), DnsError> {
        (self.visibility != Some(Visibility::Private)).ok_or_else(|| DnsError::refused(&self.domain, "public name servers do not serve a private zone"))
    }

    pub(crate) fn apex(&self) -> Result<Name, DnsError> { PresentationFormat::ZONE.absolute(&self.domain) }

    pub(crate) fn check_record_name(&self, key: &RecordKey) -> Result<(), DnsError> { self.apex()?.zone_of(&key.name).ok_or_else(|| DnsError::refused(key, "it is outside the selected zone")) }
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

// --- [CLIENTS]

#[derive(Debug, Clone)]
pub struct ZoneClient {
    pub(crate) zone: Observation<Zone>,
    pub(crate) provider: Option<Arc<dyn ZoneProvider>>,
}

impl ZoneClient {
    pub async fn open(provider: Arc<dyn ZoneProvider>, domain: &str, id: Option<&str>) -> Result<Self, DnsError> {
        let supplier = provider.provider();
        let found = match id {
            Some(id) => provider.find(Lookup::Id(id)).await?,
            None => {
                let zones = public_zones(&*provider, &PresentationFormat::ZONE.absolute(domain)?).await?;
                supplier.unique(zone_candidates(domain, &zones), zones)?
            }
        };
        match found {
            Some(zone) if zone.observed.serves(domain) => Ok(Self { zone, provider: Some(provider) }),
            Some(zone) => Err(DnsError::refused(format_args!("zone {} of {}", zone.identity.id, zone.observed.domain), "it does not serve the selected domain")),
            None => Err(supplier.refuse(id.unwrap_or(domain), id.map_or(Refusal::State("the account has no public zone for it"), |_| Refusal::Absent)).into()),
        }
    }

    pub async fn external(domain: &str) -> Result<Self, DnsError> {
        let apex = PresentationFormat::ZONE.absolute(domain)?;
        let zone = Zone { visibility: None, ..Zone::new(&PresentationFormat::ZONE.name(&apex), None, name_servers(&apex).await?) };
        let id = zone.domain.clone();
        Ok(Self { zone: Observation::new(id.clone(), id, None, true, zone), provider: None })
    }

    #[must_use]
    pub const fn zone(&self) -> &Observation<Zone> { &self.zone }

    pub async fn account(&self) -> Result<Option<String>, DnsError> {
        match (&self.zone.observed.account, &self.provider) {
            (None, Some(provider)) => Ok(provider.account().await?),
            (stated, _) => Ok(stated.clone()),
        }
    }

    #[must_use]
    pub fn is(&self, zone: &Observation<Zone>) -> bool {
        let (own, other) = (&self.zone.observed, &zone.observed);
        self.zone.identity == zone.identity && (own.provider, &own.account) == (other.provider, &other.account)
    }

    #[must_use]
    pub fn record_capabilities(&self) -> Capabilities { self.provider.as_ref().map_or_default(|provider| provider.record_capabilities(&self.zone.observed)) }

    pub fn check_ttl(&self, ttl: Ttl) -> Result<(), DnsError> {
        let domain = &self.zone.observed.domain;
        ttl.check(domain)?;
        self.provider.as_ref().map_or(Ok(()), |provider| provider.record_capabilities(&self.zone.observed).check_ttl(domain, ttl))
    }

    pub async fn records(&self, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let capabilities = self.record_capabilities();
        let shares_name = |key: &RecordKey, requested: &RecordKey| {
            key.name == requested.name && (key == requested || [key.kind, requested.kind].contains(&RecordType::CNAME) || capabilities.proxies && key.kind.is_ip_addr() && requested.kind.is_ip_addr())
        };
        let is_relevant = |row: &Observation<Record>| keys.is_none_or(|keys| keys.iter().any(|requested| shares_name(&row.observed.key, requested)));
        match keys {
            Some(keys) if keys.is_empty() => Ok(Vec::new()),
            _ => Ok(self.managed()?.records(&self.zone, keys).await?.into_iter().filter(is_relevant).collect()),
        }
    }

    pub async fn other_records(&self, known: &BTreeSet<RecordKey>) -> Result<BTreeSet<RecordKey>, DnsError> { Ok(&contents(self.managed()?, &self.zone).await? - known) }

    pub fn managed(&self) -> Result<&dyn ZoneProvider, DnsError> {
        self.provider.as_deref().ok_or_else(|| DnsError::refused(&self.zone.observed.domain, "its records are managed outside the selected providers"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn create_once(provider: &dyn ZoneProvider, domain: &str, owner: Uuid, create: impl AsyncFnOnce(Name) -> Result<Submission, ProviderError>) -> Result<Submission, ProviderError> {
    let apex = apex(provider.provider(), domain)?;
    let zones = public_zones(provider, &apex).await?;
    match zones.iter().find(|zone| zone.is_owned_by(owner)) {
        Some(own) => Ok(Submission::new(&own.identity.id, None)),
        None if zones.is_empty() => create(apex).await,
        None => Err(provider.provider().refuse(zone_candidates(domain, &zones), Refusal::State("the account already has a zone for it"))),
    }
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
async fn find_owned_zone(provider: &dyn ZoneProvider, domain: &str, owner: Uuid) -> Result<Option<Observation<Zone>>, ProviderError> {
    Ok(public_zones(provider, &apex(provider.provider(), domain)?).await?.into_iter().find(|zone| zone.is_owned_by(owner)))
}

pub async fn unused(provider: &dyn ZoneProvider, found: &Observation<Zone>) -> Result<(), ProviderError> {
    let (supplier, zone) = (provider.provider(), &found.observed);
    let unread = |error: DnsError| match error {
        DnsError::Provider(source) => source,
        error => ProviderError::sdk(supplier, "read what the zone serves")(error),
    };
    let is_delegated = async { Ok::<_, DnsError>(zone.visibility != Some(Visibility::Private) && zone.is_delegated().await?) };
    let (is_delegated, held) = join(is_delegated, contents(provider, found)).await;
    (!is_delegated.map_err(unread)?).ok_or_else(|| supplier.refuse(&zone.domain, Refusal::State("its parent zone still delegates to it")))?;
    let left = held.map_err(unread)?.pop_first();
    left.map_or(Ok(()), |record| Err(supplier.refuse(format_args!("{} with {record}", zone.domain), Refusal::State("it still holds records"))))
}

async fn public_zones(provider: &dyn ZoneProvider, apex: &Name) -> Result<Vec<Observation<Zone>>, ProviderError> {
    let is_public = |zone: &Zone| zone.visibility != Some(Visibility::Private) && zone.apex().is_ok_and(|own| own == *apex);
    provider.serving(apex).try_filter(|found| ready(is_public(&found.observed))).try_collect().await
}

fn zone_candidates(domain: &str, zones: &[Observation<Zone>]) -> String { format!("{domain} ({})", zones.iter().map(|zone| &zone.identity.id).format(", ")) }

fn apex(provider: Provider, domain: &str) -> Result<Name, ProviderError> { PresentationFormat::ZONE.absolute(domain).map_err(ProviderError::sdk(provider, "read the domain")) }

#[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
fn bare_name(name: &Name) -> String { PresentationFormat::ZONE.name(name).trim_end_matches('.').to_owned() }

async fn contents(provider: &dyn ZoneProvider, zone: &Observation<Zone>) -> Result<BTreeSet<RecordKey>, DnsError> {
    let apex = zone.observed.apex()?;
    let is_own = |key: &RecordKey| key.name == apex && matches!(key.kind, RecordType::NS | RecordType::SOA);
    Ok(provider.records(zone, None).await?.into_iter().map(|row| row.observed.key).filter(|key| !is_own(key)).collect())
}
