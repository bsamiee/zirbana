use core::{fmt, future::ready};
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use futures::{TryStreamExt, future::join3};
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::rdata::NS;
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana_accounts::{Comparison, Discovery, Fixed, Lookup, Observation, Operation, Provider, ProviderError, Refusal, Resource, Supplier};

use crate::capabilities::{Capabilities, Capacity, TtlLimits, Unsupported};
use crate::delegation::{Delegation, Share};
use crate::errors::DnsError;
use crate::name_servers::{Servers, lookup, resolver};
use crate::records::{RecordChange, RecordKey, RecordSet, Ttl, presentation::PresentationFormat};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "azure")]
pub mod azure_dns;
#[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
mod changes;
#[cfg(feature = "google")]
pub mod cloud_dns;
#[cfg(feature = "cloudflare")]
mod cloudflare;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
mod fields;
#[cfg(any(feature = "aws", feature = "google"))]
mod native_sets;
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
mod orders;
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
mod record_sets;
#[cfg(feature = "aws")]
pub mod route53;
#[cfg(any(feature = "cloudflare", feature = "digitalocean"))]
mod separate_records;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SIGNED: &str = "it is signed. Take its DS record out of the parent zone, wait for the TTL of that record and end the signing first";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROVIDERS]

#[async_trait]
pub trait ZoneProvider: Supplier<Zone> {
    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone>;

    async fn capacity(&self, zone: &Observation<Zone>) -> Result<Capacity, DnsError>;

    fn check_values(&self, _: &RecordSet) -> Result<(), DnsError> { Ok(()) }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError>;

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], previous: &[Observation<Record>], owner: Option<Uuid>) -> Result<Vec<Operation>, DnsError>;

    async fn apex_ttls(&self, zone: &Observation<Zone>) -> Result<ApexTtls, DnsError>;

    async fn set_apex_ttls(&self, zone: &Observation<Zone>, ttls: ApexTtls) -> Result<Vec<Operation>, DnsError>;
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
    pub visibility: Option<Visibility>,
    pub name_servers: BTreeSet<String>,
}

impl Resource for Zone {
    type Capabilities = Capabilities;
    type Change<'input> = Fixed;
    type Request<'input> = &'input str;

    const KIND: &'static str = "DNS zone";

    fn native_account(&self) -> Option<&str> { self.account.as_deref() }

    fn compare(_: &Observation<Self>, _: &Fixed, _: Provider, _: Capabilities) -> Comparison { Comparison::default() }
}

impl Zone {
    pub(crate) fn new(domain: &str, provider: Option<Provider>, name_servers: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let without_root = |name: &str| name.trim_end_matches('.').to_ascii_lowercase();
        let name_servers = name_servers.into_iter().map(|name| without_root(name.as_ref())).filter(|name| !name.is_empty()).collect();
        Self { domain: without_root(domain), provider, account: None, status: None, visibility: Some(Visibility::Public), name_servers }
    }

    #[must_use]
    pub fn serves(&self, domain: &str) -> bool { PresentationFormat::ZONE.absolute(domain).is_ok_and(|name| self.apex().is_ok_and(|apex| apex == name)) }

    pub fn delegation(&self, ttl: Ttl) -> Result<RecordSet, DnsError> { RecordSet::new(self.apex()?, ttl, self.servers()?.into_iter().map(|server| RData::NS(NS(server)))) }

    pub fn require_public(&self) -> Result<(), DnsError> {
        (self.visibility != Some(Visibility::Private)).ok_or_else(|| DnsError::refused(&self.domain, "public name servers do not serve a private zone"))
    }

    pub(crate) fn servers(&self) -> Result<BTreeSet<Name>, DnsError> { self.name_servers.iter().map(|server| PresentationFormat::ZONE.absolute(server)).collect() }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApexTtls {
    pub name_servers: u32,
    pub start_of_authority: Option<u32>,
}

impl ApexTtls {
    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    fn longest(domain: &str, rows: impl IntoIterator<Item = (RecordType, u32)>) -> Result<Self, DnsError> {
        let ttls = rows.into_iter().into_grouping_map().max();
        let name_servers = ttls.get(&RecordType::NS).copied().ok_or_else(|| DnsError::refused(domain, "its provider lists no NS records for its apex"))?;
        Ok(Self { name_servers, start_of_authority: ttls.get(&RecordType::SOA).copied() })
    }

    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    fn change(self, kind: RecordType, current: u32) -> Option<u32> {
        let desired = match kind {
            RecordType::NS => Some(self.name_servers),
            RecordType::SOA => self.start_of_authority,
            _ => None,
        };
        desired.filter(|ttl| *ttl != current)
    }
}

// --- [RECORDS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub key: RecordKey,
    pub content: Content,
    pub native: Value,
}

impl Record {
    #[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
    fn observe(key: RecordKey, id: Option<String>, content: Content, native: Value) -> Observation<Self> {
        let id = id.unwrap_or_else(|| key.to_string());
        let content = match key.kind {
            RecordType::SOA => Content::Managed,
            kind if kind.is_dnssec() && kind != RecordType::DS => Content::Signing,
            _ => content,
        };
        Observation::new(id.clone(), id, None, true, Self { key, content, native })
    }

    pub fn set(&self) -> Result<&RecordSet, DnsError> {
        let Self { key, content, .. } = self;
        match content {
            Content::Set(set) => Ok(set),
            Content::Unreadable { reason } => Err(DnsError::protocol(format_args!("read {key}"))(reason.clone())),
            Content::Alias { .. } | Content::Routed(_) | Content::Managed | Content::Signing => Err(DnsError::refused(format_args!("{key}, {content},"), "its provider alone can answer it")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Content {
    #[display("a record set")]
    Set(RecordSet),
    #[display("an alias of {target}")]
    Alias { target: String },
    #[display("a set with {_0}")]
    Routed(Routing),
    #[display("a record that the provider manages")]
    Managed,
    #[display("a record that signs the zone")]
    Signing,
    #[display("an unreadable record")]
    Unreadable { reason: String },
}

impl Content {
    #[must_use]
    pub const fn set(&self) -> Option<&RecordSet> { if let Self::Set(set) = self { Some(set) } else { None } }
}

impl From<Result<RecordSet, DnsError>> for Content {
    fn from(set: Result<RecordSet, DnsError>) -> Self { set.map_or_else(|error| Self::Unreadable { reason: error.to_string() }, Self::Set) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Routing {
    #[display("a failover policy")]
    Failover,
    #[display("a geolocation policy")]
    Geolocation,
    #[display("a geoproximity policy")]
    Geoproximity,
    #[display("a health check")]
    HealthCheck,
    #[display("an IP-based policy")]
    IpBased,
    #[display("a latency policy")]
    Latency,
    #[display("a multivalue answer policy")]
    MultivalueAnswer,
    #[display("a routing policy")]
    Other,
    #[display("a traffic policy")]
    TrafficPolicy,
    #[display("a weighted policy")]
    Weighted,
}

// --- [CLIENTS]

#[derive(Debug, Clone)]
pub struct ZoneClient {
    pub(crate) zone: Observation<Zone>,
    pub(crate) provider: Option<Arc<dyn ZoneProvider>>,
    pub(crate) servers: Servers,
    pub(crate) resolver: TokioResolver,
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
            Some(zone) if zone.observed.serves(domain) => Ok(Self { zone, provider: Some(provider), servers: Servers::Delegated, resolver: resolver()? }),
            Some(zone) => Err(DnsError::refused(format_args!("zone {} of {}", zone.identity.id, zone.observed.domain), "it does not serve the selected domain")),
            None => Err(supplier.refuse(id.unwrap_or(domain), id.map_or(Refusal::State("the account has no public zone for it"), |_| Refusal::Absent)).into()),
        }
    }

    pub async fn external(domain: &str, resolver: TokioResolver) -> Result<Self, DnsError> {
        let apex = PresentationFormat::ZONE.absolute(domain)?;
        let zone = Zone { visibility: None, ..Zone::new(&PresentationFormat::ZONE.name(&apex), None, lookup(&resolver, &apex).await?) };
        let id = zone.domain.clone();
        Ok(Self { zone: Observation::new(id.clone(), id, None, true, zone), provider: None, servers: Servers::Delegated, resolver })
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

    pub fn managed(&self) -> Result<&dyn ZoneProvider, DnsError> {
        self.provider.as_deref().ok_or_else(|| DnsError::refused(&self.zone.observed.domain, "its records are managed outside the selected providers"))
    }

    // --- [CAPACITY]

    #[must_use]
    pub fn capabilities(&self) -> Capabilities { self.provider.as_ref().map_or_default(|provider| provider.capabilities()) }

    pub async fn capacity(&self) -> Result<Capacity, DnsError> { self.managed()?.capacity(&self.zone).await }

    pub fn check(&self, set: &RecordSet) -> Result<(), DnsError> {
        self.zone.observed.check_record_name(set.key())?;
        match self.provider.as_deref() {
            Some(provider) => self.check_set(provider, &provider.capabilities(), set),
            None => self.check_ttl(set.ttl()).map_err(|reason| DnsError::Unsupported { key: set.key().clone(), reason, source: None }),
        }
    }

    pub fn check_ttl(&self, ttl: Ttl) -> Result<(), Unsupported> {
        let unmanaged = || TtlLimits { automatic: true, ..TtlLimits::default() };
        self.provider.as_ref().map_or_else(unmanaged, |provider| provider.capabilities().ttl).check(ttl)
    }

    pub async fn refusals(&self, sets: &[RecordSet], replaced: &[Observation<Record>]) -> Result<Vec<DnsError>, DnsError> {
        if sets.is_empty() {
            return Ok(Vec::new());
        }
        let (provider, zone, capacity) = (self.managed()?, &self.zone.observed, self.capacity().await?);
        let used = match capacity.quota.used {
            None if capacity.quota.limit.is_some() => Some(provider.records(&self.zone, None).await?.len()),
            used => used,
        };
        let demand = capacity.demand(sets).saturating_sub(replaced.len());
        let exceeded = capacity.quota.limit.zip(used).filter(|(limit, used)| used.saturating_add(demand) > *limit);
        let full = exceeded.map(|(limit, used)| DnsError::refused(format_args!("{} with {demand} more beside {used} of {limit}", zone.domain), "it would hold more records than its quota"));
        let single = sets.iter().filter_map(|set| zone.check_record_name(set.key()).and_then(|()| self.check_set(provider, &capacity.capabilities, set)).err());
        let shared = capacity.refusals(sets).map(|(key, reason)| DnsError::Unsupported { key: key.clone(), reason, source: None });
        Ok(single.chain(shared).chain(full).collect())
    }

    pub(crate) fn check_set(&self, provider: &dyn ZoneProvider, capabilities: &Capabilities, set: &RecordSet) -> Result<(), DnsError> {
        capabilities.check(&self.zone.observed.apex()?, set).map_err(|reason| DnsError::Unsupported { key: set.key().clone(), reason, source: None })?;
        provider.check_values(set)
    }

    // --- [RECORDS]

    pub async fn records(&self, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let capabilities = self.capabilities();
        let shares_name = |key: &RecordKey, requested: &RecordKey| {
            key.name == requested.name && (key == requested || [key.kind, requested.kind].contains(&RecordType::CNAME) || capabilities.proxies && key.kind.is_ip_addr() && requested.kind.is_ip_addr())
        };
        let is_relevant = |row: &Observation<Record>| keys.is_none_or(|keys| keys.iter().any(|requested| shares_name(&row.observed.key, requested)));
        match keys {
            Some(keys) if keys.is_empty() => Ok(Vec::new()),
            _ => Ok(self.managed()?.records(&self.zone, keys).await?.into_iter().filter(is_relevant).collect()),
        }
    }

    pub async fn contents(&self) -> Result<Vec<Observation<Record>>, DnsError> { contents(self.managed()?, &self.zone).await }

    pub async fn other_records(&self, known: &BTreeSet<RecordKey>) -> Result<BTreeSet<RecordKey>, DnsError> {
        Ok(self.contents().await?.into_iter().map(|row| row.observed.key).filter(|key| !known.contains(key)).collect())
    }

    // --- [APEX]

    pub async fn apex_ttls(&self) -> Result<ApexTtls, DnsError> { self.managed()?.apex_ttls(&self.zone).await }

    pub async fn set_apex_ttls(&self, ttls: ApexTtls) -> Result<Vec<Operation>, DnsError> { self.managed()?.set_apex_ttls(&self.zone, ttls).await }

    // --- [REMOVAL]

    pub async fn check_removal(&self) -> Result<(), DnsError> { check_removal(self.managed()?, &self.zone, &self.resolver).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOOKUP]

async fn public_zones(provider: &dyn ZoneProvider, apex: &Name) -> Result<Vec<Observation<Zone>>, ProviderError> {
    let is_public = |zone: &Zone| zone.visibility != Some(Visibility::Private) && zone.apex().is_ok_and(|own| own == *apex);
    provider.serving(apex).try_filter(|found| ready(is_public(&found.observed))).try_collect().await
}

fn zone_candidates(domain: &str, zones: &[Observation<Zone>]) -> String { format!("{domain} ({})", zones.iter().map(|zone| &zone.identity.id).format(", ")) }

// --- [REMOVAL]

async fn check_removal(provider: &dyn ZoneProvider, found: &Observation<Zone>, resolver: &TokioResolver) -> Result<(), DnsError> {
    let (supplier, zone) = (provider.provider(), &found.observed);
    let share = async {
        match zone.visibility {
            Some(Visibility::Private) => Ok(Share::None),
            Some(Visibility::Public) | None => Delegation::read(resolver, &zone.domain).await?.referred_share(resolver, zone).await,
        }
    };
    let (share, capacity, contents) = join3(share, provider.capacity(found), contents(provider, found)).await;
    let (capacity, record) = (capacity?, contents?.into_iter().map(|row| row.observed.key).min());
    record.map_or(Ok(()), |record| Err(supplier.refuse(format_args!("{} with {record}", zone.domain), Refusal::State("it still holds records"))))?;
    capacity.protected.first().map_or(Ok(()), |key| Err(supplier.refuse(format_args!("{} with a protection of {key}", zone.domain), Refusal::State("the protection has to go first"))))?;
    (!capacity.is_signed).ok_or_else(|| supplier.refuse(&zone.domain, Refusal::State(SIGNED)))?;
    Ok(matches!(share?, Share::None).ok_or_else(|| supplier.refuse(&zone.domain, Refusal::State("its parent zone still delegates to it")))?)
}

async fn contents(provider: &dyn ZoneProvider, zone: &Observation<Zone>) -> Result<Vec<Observation<Record>>, DnsError> {
    let apex = zone.observed.apex()?;
    let is_own = |row: &Observation<Record>| is_authority(&apex, &row.observed.key) || row.observed.content == Content::Signing;
    Ok(provider.records(zone, None).await?.into_iter().filter(|row| !is_own(row)).collect())
}

// --- [NAMES]

fn is_authority(apex: &Name, key: &RecordKey) -> bool { key.name == *apex && matches!(key.kind, RecordType::NS | RecordType::SOA) }

#[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
fn apex(provider: Provider, domain: &str) -> Result<Name, ProviderError> { PresentationFormat::ZONE.absolute(domain).map_err(ProviderError::sdk(provider, "read the domain")) }

#[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
fn bare_name(name: &Name) -> String { PresentationFormat::ZONE.name(name).trim_end_matches('.').to_owned() }
