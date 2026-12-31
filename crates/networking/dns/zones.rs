use core::{fmt, future::ready};
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use futures::{Stream, StreamExt, TryStreamExt, future::join3, stream};
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::rdata::NS;
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;
use zirbana_accounts::{Condition, Discovery, Limits, Lookup, Mutations, Observation, Operation, Provider, ProviderError, Refusal, Resource, Submission, Supplier};

use crate::capabilities::{Capabilities, Capacity, TtlLimits, Unsupported};
use crate::changes::{RecordChange, Write};
use crate::delegation::{Delegation, Share};
use crate::errors::DnsError;
use crate::name_servers::{Servers, lookup, resolver};
use crate::records::{RecordKey, RecordSet, Ttl, presentation::PresentationFormat};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "azure")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
mod azure_dns;
#[cfg(feature = "google")]
mod cloud_dns;
#[cfg(feature = "cloudflare")]
mod cloudflare;
#[cfg(feature = "digitalocean")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
mod digitalocean;
#[cfg(feature = "aws")]
mod route53;

// --- [VALUES] --------------------------------------------------------------------------

const AUTHORITY: [RecordType; 2] = [RecordType::NS, RecordType::SOA];

pub(crate) const SIGNED: &str = "it is signed. Take its DS record out of the parent zone, wait for the TTL of that record and end the signing first";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROVIDERS]

#[async_trait]
pub trait ZoneProvider: Supplier<Zone> {
    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone>;

    async fn current_capabilities(&self) -> Result<Capabilities, DnsError> { Ok(self.capabilities()) }

    async fn capacity(&self, zone: &Observation<Zone>) -> Result<Capacity, DnsError>;

    fn check_values(&self, _: &RecordSet) -> Result<(), DnsError> { Ok(()) }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError>;

    async fn send(&self, zone: &Observation<Zone>, writes: &[Write<'_>], owner: Option<Uuid>) -> Result<Operation, DnsError>;

    async fn set_ttl(&self, zone: &Observation<Zone>, row: &Observation<Record>, _: u32) -> Result<Operation, ProviderError> {
        Err(self.provider().refuse(format_args!("{} of {}", row.observed.key, zone.observed.domain), Refusal::Unsupported("the provider changes no TTL by itself")))
    }

    async fn apex_ttls(&self, zone: &Observation<Zone>) -> Result<ApexTtls, DnsError> { ApexTtls::longest(&zone.observed.domain, &authority(self, zone).await?) }

    async fn set_apex_ttls(&self, zone: &Observation<Zone>, ttls: ApexTtls) -> Result<Operation, DnsError> {
        let rows = authority(self, zone).await?;
        ApexTtls::longest(&zone.observed.domain, &rows)?;
        let changes = rows.iter().filter_map(|row| Some((row, ttls.change(row.observed.key.kind, row.observed.ttl?)?)));
        Ok(Mutations::new().then_each(changes.map(|(row, ttl)| self.set_ttl(zone, row, ttl))).await?)
    }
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
    type Request<'input> = &'input str;

    const KIND: &'static str = "DNS zone";

    fn native_account(&self) -> Option<&str> { self.account.as_deref() }
}

impl Zone {
    pub(crate) fn new(domain: &str, provider: Option<Provider>, name_servers: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let without_root = |name: &str| name.trim_end_matches('.').to_ascii_lowercase();
        let name_servers = name_servers.into_iter().map(|name| without_root(name.as_ref())).filter(|name| !name.is_empty()).collect();
        Self { domain: without_root(domain), provider, account: None, status: None, visibility: Some(Visibility::Public), name_servers }
    }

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
    fn longest(domain: &str, rows: &[Observation<Record>]) -> Result<Self, DnsError> {
        let ttls = rows.iter().filter_map(|row| Some((row.observed.key.kind, row.observed.ttl?))).into_grouping_map().max();
        let name_servers = ttls.get(&RecordType::NS).copied().ok_or_else(|| DnsError::refused(domain, "its provider lists no NS records for its apex"))?;
        Ok(Self { name_servers, start_of_authority: ttls.get(&RecordType::SOA).copied() })
    }

    fn change(self, kind: RecordType, current: u32) -> Option<u32> {
        let desired = if kind == RecordType::NS { Some(self.name_servers) } else { self.start_of_authority };
        desired.filter(|ttl| *ttl != current)
    }
}

// --- [RECORDS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub key: RecordKey,
    pub ttl: Option<u32>,
    pub content: Content,
    pub native: Value,
}

impl Record {
    fn observe(id: Option<String>, native_kind: &str, record: Self) -> Observation<Self> {
        let id = id.unwrap_or_else(|| record.key.to_string());
        let content = match (record.key.kind, record.content) {
            (RecordType::SOA, _) => Content::Managed,
            (kind, _) if kind.is_dnssec() && kind != RecordType::DS => Content::Signing,
            (RecordType::ZERO, Content::Unreadable { .. }) => Content::Unreadable { reason: format!("its type {native_kind} is unknown here") },
            (_, content) => content,
        };
        Observation::new(id.clone(), id, None, Condition::Ready, Self { content, ..record })
    }

    pub fn set(&self) -> Result<&RecordSet, DnsError> { self.content.set().ok_or_else(|| self.content.bound(&self.key)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Content {
    Set(RecordSet),
    #[display("an alias of {target}")]
    Alias {
        target: String,
    },
    #[display("a set that its provider routes by {}", policies.join(", "))]
    Routed {
        policies: Vec<String>,
    },
    #[display("a record that the provider manages")]
    Managed,
    #[display("a record that signs the zone")]
    Signing,
    #[display("an unreadable record ({reason})")]
    Unreadable {
        reason: String,
    },
}

impl Content {
    pub const fn set(&self) -> Option<&RecordSet> { if let Self::Set(set) = self { Some(set) } else { None } }

    pub(crate) fn bound(&self, key: &RecordKey) -> DnsError {
        if let Self::Unreadable { reason } = self {
            DnsError::protocol(format_args!("read {key}"))(reason.clone())
        } else {
            DnsError::refused(format_args!("{key}, {self},"), "its provider alone can answer it")
        }
    }
}

impl From<Result<RecordSet, DnsError>> for Content {
    fn from(set: Result<RecordSet, DnsError>) -> Self { set.map_or_else(|error| Self::Unreadable { reason: error.to_string() }, Self::Set) }
}

// --- [CLIENTS]

#[derive(Debug, Clone)]
pub struct ZoneClient {
    pub(crate) zone: Observation<Zone>,
    pub(crate) provider: Option<Arc<dyn ZoneProvider>>,
    pub(crate) servers: Servers,
    pub(crate) resolver: TokioResolver,
    pub(crate) mirror: Option<Box<Self>>,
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
        let absent = id.map_or(Refusal::State("the account has no public zone for it"), |_| Refusal::Absent);
        let zone = found.ok_or_else(|| supplier.refuse(id.unwrap_or(domain), absent))?;
        zone.observed.serves(domain).ok_or_else(|| DnsError::refused(format_args!("zone {} of {}", zone.identity.id, zone.observed.domain), "it does not serve the selected domain"))?;
        let account = match &zone.observed.account {
            Some(account) => Some(account.clone()),
            None => provider.account().await?,
        };
        Ok(Self { zone: zone.map(|zone| Zone { account, ..zone }), provider: Some(provider), servers: Servers::Delegated, resolver: resolver()?, mirror: None })
    }

    pub async fn external(domain: &str, resolver: TokioResolver) -> Result<Self, DnsError> {
        let apex = PresentationFormat::ZONE.absolute(domain)?;
        let zone = Zone { visibility: None, ..Zone::new(&PresentationFormat::ZONE.name(&apex), None, lookup(&resolver, &apex).await?) };
        let id = zone.domain.clone();
        Ok(Self { zone: Observation::new(id.clone(), id, None, Condition::Ready, zone), provider: None, servers: Servers::Delegated, resolver, mirror: None })
    }

    pub const fn zone(&self) -> &Observation<Zone> { &self.zone }

    pub fn is(&self, zone: &Observation<Zone>) -> bool {
        let (own, other) = (&self.zone.observed, &zone.observed);
        self.zone.identity == zone.identity && own.provider == other.provider && own.account.as_ref().zip(other.account.as_ref()).is_none_or(|(own, other)| own == other)
    }

    pub fn managed(&self) -> Result<&dyn ZoneProvider, DnsError> {
        self.provider.as_deref().ok_or_else(|| DnsError::refused(&self.zone.observed.domain, "its records are managed outside the selected providers"))
    }

    // --- [CAPACITY]

    pub fn capabilities(&self) -> Capabilities {
        let unmanaged = || Capabilities { ttl: TtlLimits { automatic: true, .. }, proxies: true, flattens_cnames: true, .. };
        self.provider.as_ref().map_or_else(unmanaged, |provider| provider.capabilities())
    }

    pub async fn capacity(&self) -> Result<Capacity, DnsError> { self.managed()?.capacity(&self.zone).await }

    pub fn check(&self, set: &RecordSet) -> Result<(), DnsError> { self.check_set(self.provider.as_deref(), &self.capabilities(), set) }

    pub fn check_ttl(&self, ttl: Ttl) -> Result<(), Unsupported> { self.capabilities().check_ttl(ttl) }

    pub async fn refusals(&self, changes: &[RecordChange]) -> Result<Vec<DnsError>, DnsError> {
        if changes.is_empty() {
            return Ok(Vec::new());
        }
        let Capacity { capabilities, limit, used, protected, .. } = self.capacity().await?;
        let used = match used {
            None if limit.is_some() => Some(self.records(None).await?.len()),
            used => used,
        };
        let demand = changes.iter().filter_map(|change| change.desired.as_ref()).map(|set| if capabilities.separate_records { set.values().len() } else { 1 }).sum::<usize>();
        let demand = demand.saturating_sub(changes.iter().map(|change| change.previous.len()).sum());
        let exceeded = limit.zip(used).filter(|(limit, used)| used.saturating_add(demand) > *limit);
        let domain = &self.zone.observed.domain;
        let full = exceeded.map(|(limit, used)| DnsError::refused(format_args!("{domain} with {demand} more beside {used} of {limit}"), "it would hold more records than its quota"));
        let protected = changes.iter().map(|change| &change.key).filter(|key| protected.contains(*key)).map(|key| DnsError::unsupported(key)(Unsupported::Protected));
        Ok(self.unsupported(&capabilities, changes).into_iter().chain(protected).chain(full).collect())
    }

    pub(crate) fn check_set(&self, provider: Option<&dyn ZoneProvider>, capabilities: &Capabilities, set: &RecordSet) -> Result<(), DnsError> {
        self.zone.observed.check_record_name(set.key())?;
        capabilities.check(&self.zone.observed.apex()?, set).map_err(DnsError::unsupported(set.key()))?;
        provider.map_or(Ok(()), |provider| provider.check_values(set))
    }

    // --- [RECORDS]

    pub async fn records(&self, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let proxies = self.capabilities().proxies;
        let shares_name = |key: &RecordKey, requested: &RecordKey| {
            key.name == requested.name && (key == requested || [key.kind, requested.kind].contains(&RecordType::CNAME) || proxies && key.kind.is_ip_addr() && requested.kind.is_ip_addr())
        };
        let is_relevant = |row: &Observation<Record>| keys.is_none_or(|keys| keys.iter().any(|requested| shares_name(&row.observed.key, requested)));
        match keys {
            Some(keys) if keys.is_empty() => Ok(Vec::new()),
            _ => Ok(self.managed()?.records(&self.zone, keys).await?.into_iter().filter(is_relevant).collect()),
        }
    }

    pub async fn contents(&self) -> Result<Vec<Observation<Record>>, DnsError> { contents(self.managed()?, &self.zone).await }

    // --- [APEX]

    pub async fn apex_ttls(&self) -> Result<ApexTtls, DnsError> { self.managed()?.apex_ttls(&self.zone).await }

    pub async fn set_apex_ttls(&self, ttls: ApexTtls) -> Result<Operation, DnsError> { self.managed()?.set_apex_ttls(&self.zone, ttls).await }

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

async fn own_zone(provider: &dyn ZoneProvider, domain: &str, owner: Uuid) -> Result<Option<Observation<Zone>>, ProviderError> {
    Ok(public_zones(provider, &apex(provider.provider(), domain)?).await?.into_iter().find(|zone| zone.is_owned_by(owner)))
}

async fn create_once(provider: &dyn ZoneProvider, domain: &str, owner: Uuid, create: impl AsyncFnOnce(Name) -> Result<Submission, ProviderError>) -> Result<Submission, ProviderError> {
    let apex = apex(provider.provider(), domain)?;
    let zones = public_zones(provider, &apex).await?;
    match zones.iter().find(|zone| zone.is_owned_by(owner)) {
        Some(own) => Ok(Submission::new(&own.identity.id, ())),
        None if zones.is_empty() => create(apex).await,
        None => Err(provider.provider().refuse(zone_candidates(domain, &zones), Refusal::State("the account already has a zone for it"))),
    }
}

async fn list_record_sets<T, Place, Rows>(
    limits: Limits,
    places: Option<BTreeSet<Place>>,
    page: usize,
    whole: impl Stream<Item = Result<T, ProviderError>>,
    read: impl Fn(Place) -> Rows,
) -> Result<Vec<T>, ProviderError>
where
    Rows: Future<Output = Result<Vec<T>, ProviderError>>,
{
    let limit = places.as_ref().map_or(usize::MAX, |places| page * (places.len().saturating_sub(1) / limits.concurrency));
    let records = whole.take(limit).try_collect::<Vec<_>>().await?;
    match places {
        Some(places) if records.len() == limit => stream::iter(places.into_iter().map(read).collect_vec()).buffered(limits.concurrency.get()).try_concat().await,
        _ => Ok(records),
    }
}

fn policies(native: &Value, others: &[&str]) -> Vec<String> { native.as_object().into_iter().flat_map(Map::keys).filter(|field| !others.contains(&field.as_str())).cloned().collect() }

// --- [REMOVAL]

async fn check_removal(provider: &dyn ZoneProvider, found: &Observation<Zone>, resolver: &TokioResolver) -> Result<(), DnsError> {
    let (supplier, zone) = (provider.provider(), &found.observed);
    let share = async {
        match zone.visibility {
            Some(Visibility::Private) => Ok(Share::None),
            Some(Visibility::Public) | None => Delegation::read(resolver, &zone.domain).await?.referring().share(resolver, zone).await,
        }
    };
    let (share, capacity, contents) = join3(share, provider.capacity(found), contents(provider, found)).await;
    let (capacity, record) = (capacity?, contents?.into_iter().map(|row| row.observed.key).min());
    record.map_or(Ok(()), |record| Err(supplier.refuse(format_args!("{} with {record}", zone.domain), Refusal::State("it still holds records"))))?;
    capacity.protected.first().map_or(Ok(()), |key| Err(supplier.refuse(format_args!("{} with a protection of {key}", zone.domain), Refusal::State("the protection has to go first"))))?;
    (!capacity.is_signed).ok_or_else(|| supplier.refuse(&zone.domain, Refusal::State(SIGNED)))?;
    Ok(matches!(share?, Share::None).ok_or_else(|| supplier.refuse(&zone.domain, Refusal::State("its parent zone still delegates to it")))?)
}

async fn check_unused(provider: &dyn ZoneProvider, zone: &Observation<Zone>) -> Result<(), ProviderError> {
    let checked = async { check_removal(provider, zone, &resolver()?).await };
    checked.await.map_err(|error| if let DnsError::Provider(source) = error { source } else { ProviderError::sdk(provider.provider(), "read what the zone serves")(error) })
}

async fn contents(provider: &dyn ZoneProvider, zone: &Observation<Zone>) -> Result<Vec<Observation<Record>>, DnsError> {
    let apex = zone.observed.apex()?;
    Ok(provider.records(zone, None).await?.into_iter().filter(|row| !is_authority(&apex, &row.observed.key) && row.observed.content != Content::Signing).collect())
}

// --- [APEX]

fn is_authority(apex: &Name, key: &RecordKey) -> bool { key.name == *apex && AUTHORITY.contains(&key.kind) }

async fn authority<Account: ZoneProvider + ?Sized>(account: &Account, zone: &Observation<Zone>) -> Result<Vec<Observation<Record>>, DnsError> {
    let name = zone.observed.apex()?;
    let keys = AUTHORITY.into_iter().map(|kind| RecordKey { name: name.clone(), kind }).collect::<BTreeSet<_>>();
    Ok(account.records(zone, Some(&keys)).await?.into_iter().filter(|row| keys.contains(&row.observed.key)).collect())
}

// --- [NAMES]

fn apex(provider: Provider, domain: &str) -> Result<Name, ProviderError> { PresentationFormat::ZONE.absolute(domain).map_err(ProviderError::sdk(provider, "read the domain")) }

fn bare_name(name: &Name) -> String { PresentationFormat::ZONE.name(name).trim_end_matches('.').to_owned() }

fn single_name(keys: Option<&BTreeSet<RecordKey>>) -> Option<String> { keys?.iter().map(|key| &key.name).dedup().exactly_one().ok().map(bare_name) }
