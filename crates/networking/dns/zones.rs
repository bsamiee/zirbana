use core::fmt;
use core::future::ready;
use core::net::IpAddr;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use futures::future::{join, join_all};
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::rdata::NS;
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Discovery, Fixed, Lookup, Observation, Operation, Provider, ProviderError, Refusal, Resource, Standing, Submission, Supplier};

use crate::changes::{Capabilities, Record, RecordChange};
use crate::delegation::{Delegation, delegation, name_servers, resolver};
use crate::errors::DnsError;
use crate::records::presentation::TextForm;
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
    pub fn serves(&self, domain: &str) -> bool { absolute(domain).is_ok_and(|name| self.apex().is_ok_and(|apex| apex == name)) }

    pub fn delegation(&self, ttl: Ttl) -> Result<RecordSet, DnsError> { RecordSet::new(self.apex()?, ttl, self.servers()?.into_iter().map(|server| RData::NS(NS(server)))) }

    pub async fn is_delegated(&self) -> Result<bool, DnsError> {
        let resolver = resolver()?;
        let delegation = delegation(&resolver, &self.apex()?).await.map_err(DnsError::exchange("read the delegation of the zone"))?;
        let own = (!delegation.servers.is_empty()).then(|| self.servers()).transpose()?.unwrap_or_default();
        let shares_address = async {
            let (listed, delegated) = join(addresses(&resolver, &delegation, &own), addresses(&resolver, &delegation, &delegation.servers)).await;
            Ok::<_, DnsError>(!listed?.is_disjoint(&delegated?))
        };
        Ok(!own.is_disjoint(&delegation.servers) || shares_address.await?)
    }

    fn servers(&self) -> Result<BTreeSet<Name>, DnsError> {
        (!self.name_servers.is_empty()).ok_or_else(|| DnsError::refused(&self.domain, "its provider lists no name servers for it"))?;
        self.name_servers.iter().map(|server| absolute(server)).collect()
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
        let zone = match id {
            Some(id) => match provider.find(Lookup::Id(id)).await? {
                Some(found) if found.observed.serves(domain) => Ok(found),
                Some(found) => Err(DnsError::refused(format_args!("zone {id} of {}", found.observed.domain), "it does not serve the selected domain")),
                None => Err(provider.provider().refuse(id, Refusal::Absent).into()),
            },
            None => public(&*provider, domain).await?.ok_or_else(|| DnsError::refused(domain, "the selected account has no public zone for it")),
        }?;
        Ok(Self { zone, provider: Some(provider) })
    }

    pub async fn external(domain: &str) -> Result<Self, DnsError> {
        let apex = absolute(domain)?;
        let zone = Zone { visibility: None, ..Zone::new(&TextForm::Zone.name(&apex), None, name_servers(&apex).await?) };
        let id = zone.domain.clone();
        Ok(Self { zone: Observation::new(id.clone(), id, None, true, zone), provider: None })
    }

    #[must_use]
    pub const fn zone(&self) -> &Observation<Zone> { &self.zone }

    #[must_use]
    pub fn is(&self, zone: &Observation<Zone>) -> bool {
        let (own, other) = (&self.zone.observed, &zone.observed);
        self.zone.identity == zone.identity && (own.provider, &own.account) == (other.provider, &other.account)
    }

    #[must_use]
    pub fn chooses_ttl(&self) -> bool { self.provider.as_ref().is_none_or(|provider| provider.capabilities().proxies) }

    pub async fn records(&self, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let shares_name = |key: &RecordKey, wanted: &RecordKey| key.name == wanted.name && (key == wanted || [key.kind, wanted.kind].contains(&RecordType::CNAME));
        let is_relevant = |row: &Observation<Record>| keys.is_none_or(|keys| keys.iter().any(|wanted| shares_name(&row.observed.key, wanted)));
        Ok(self.managed()?.records(&self.zone, keys).await?.into_iter().filter(is_relevant).collect())
    }

    pub async fn other_records(&self, known: &BTreeSet<RecordKey>) -> Result<BTreeSet<RecordKey>, DnsError> {
        Ok(&contents(self.managed()?, &self.zone).await? - known)
    }

    pub fn managed(&self) -> Result<&dyn ZoneProvider, DnsError> {
        self.provider.as_deref().ok_or_else(|| DnsError::refused(&self.zone.observed.domain, "its records are managed outside the selected providers"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn made(provider: &dyn ZoneProvider, domain: &str, owner: Uuid) -> Result<Option<Submission>, ProviderError> {
    let zones = public_zones(provider, domain).await?;
    let made = zones.iter().find(|zone| zone.is_owned_by(owner)).map(|zone| Submission::new(&zone.identity.id, None));
    match made {
        None if !zones.is_empty() => Err(provider.provider().refuse(identified(domain, zones), Refusal::State("the account already has a zone for it"))),
        made => Ok(made),
    }
}

pub async fn unused(provider: &dyn ZoneProvider, found: &Observation<Zone>) -> Result<(), ProviderError> {
    let zone = &found.observed;
    let refuse = |subject: &dyn fmt::Display, reason| DnsError::from(provider.provider().refuse(subject, Refusal::State(reason)));
    let undelegated = async {
        let is_delegated = zone.visibility != Some(Visibility::Private) && zone.is_delegated().await?;
        (!is_delegated).ok_or_else(|| refuse(&zone.domain, "its parent zone still delegates to it"))
    };
    let emptied = async {
        let left = contents(provider, found).await?.pop_first();
        left.map_or(Ok(()), |record| Err(refuse(&format_args!("{} with {record}", zone.domain), "it still holds records")))
    };
    let (undelegated, emptied) = join(undelegated, emptied).await;
    undelegated.and(emptied).map_err(|error| error.at(provider.provider()))
}

async fn public(provider: &dyn ZoneProvider, domain: &str) -> Result<Option<Observation<Zone>>, ProviderError> {
    let zones = public_zones(provider, domain).await?.into_iter().at_most_one();
    zones.map_err(|zones| ProviderError::ambiguous(provider.provider(), identified(domain, zones)))
}

async fn public_zones(provider: &dyn ZoneProvider, domain: &str) -> Result<Vec<Observation<Zone>>, ProviderError> {
    let name = TextForm::Zone.name(&absolute(domain).map_err(|error| error.at(provider.provider()))?);
    let zones = provider.serving(name.trim_end_matches('.')).try_filter(|found| ready(found.observed.visibility != Some(Visibility::Private) && found.observed.serves(&name)));
    zones.try_collect().await
}

fn identified(domain: &str, zones: impl IntoIterator<Item = Observation<Zone>>) -> String { format!("{domain} ({})", zones.into_iter().map(|zone| zone.identity.id).format(", ")) }

async fn contents(provider: &dyn ZoneProvider, zone: &Observation<Zone>) -> Result<BTreeSet<RecordKey>, DnsError> {
    let apex = zone.observed.apex()?;
    let is_own = |key: &RecordKey| key.name == apex && matches!(key.kind, RecordType::NS | RecordType::SOA);
    Ok(provider.records(zone, None).await?.into_iter().map(|row| row.observed.key).filter(|key| !is_own(key)).collect())
}

async fn addresses(resolver: &TokioResolver, delegation: &Delegation, servers: &BTreeSet<Name>) -> Result<BTreeSet<IpAddr>, DnsError> {
    let found = join_all(servers.iter().map(|server| delegation.addresses(resolver, server))).await;
    Ok(found.into_iter().collect::<Result<Vec<_>, _>>().map_err(DnsError::exchange("resolve the name servers of the zone"))?.into_iter().flatten().collect())
}

impl DnsError {
    fn at(self, provider: Provider) -> ProviderError {
        match self {
            Self::Provider(source) => source,
            Self::Protocol { operation: Cow::Borrowed(operation), source } | Self::Exchange { operation: Cow::Borrowed(operation), source } => ProviderError::sdk(provider, operation)(source),
            Self::Refused { subject, reason } => provider.refuse(subject, reason),
            error => ProviderError::sdk(provider, "use the zone")(error),
        }
    }
}
