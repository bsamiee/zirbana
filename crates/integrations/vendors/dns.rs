use core::{error, fmt};
use std::collections::BTreeSet;

use itertools::Itertools;
pub use propagation::{Answer, AuthorityEvidence, Propagation, propagation, withdrawal};
pub use records::{Challenge, ChangeId, ChangeStatus, Concurrency, Edit, Name, Plan, RData, Receipt, RecordKey, RecordSet, RecordType, Ttl, challenge, plan, resume};
use serde::{Deserialize, Serialize};
use zirbana_document::dns::Zone;
use zirbana_document::identity::ZoneId;
pub use zones::{PublicZone, ZoneAction, ZoneIntent, ZonePlan, ZoneReceipt};

use crate::account::Accounts;
use crate::error::VendorsError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(tag = "provider", rename_all = "kebab-case")]
pub enum Authority {
    #[display("external DNS")]
    External,
    #[display("Cloudflare zone {zone} in account {account} ({status})")]
    Cloudflare { account: String, zone: String, status: String },
    #[display("DigitalOcean")]
    Digitalocean,
    #[display("Route 53 hosted zone {zone}")]
    Aws { zone: String },
    #[display("Google Cloud DNS zone {zone} in project {project}")]
    Google {
        project: String,
        zone: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        native_id: Option<u64>,
    },
    #[display("Azure DNS resource {resource}")]
    Azure { resource: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Private,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    pub domain: String,
    #[serde(flatten)]
    pub authority: Authority,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<Visibility>,
    pub name_servers: BTreeSet<String>,
}

impl Observation {
    #[must_use]
    pub fn same_authority(&self, other: &Self) -> bool {
        self.domain == other.domain
            && self.visibility == other.visibility
            && match (&self.authority, &other.authority) {
                (Authority::Cloudflare { account, zone, .. }, Authority::Cloudflare { account: found_account, zone: found_zone, .. }) => (account, zone) == (found_account, found_zone),
                _ => self.authority == other.authority,
            }
    }
}

impl fmt::Display for Observation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} through {}", self.domain, self.authority)?;
        self.visibility.into_iter().try_for_each(|visibility| write!(f, ", {visibility}"))?;
        match self.name_servers.first() {
            None => f.write_str(", no nameservers returned"),
            Some(_) => write!(f, ", nameservers {}", self.name_servers.iter().format(", ")),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn observed(zone: &ZoneId, authority: Authority, visibility: Option<Visibility>, names: impl IntoIterator<Item = impl AsRef<str>>) -> Observation {
    let name_servers = names.into_iter().map(|name| name.as_ref().trim_end_matches('.').to_ascii_lowercase()).collect();
    Observation { domain: zone.domain.to_string(), authority, visibility, name_servers }
}

fn failed<E: Into<Box<dyn error::Error + Send + Sync>>>(zone: &ZoneId, operation: &'static str) -> impl FnOnce(E) -> VendorsError {
    move |source| VendorsError::Read { zone: zone.clone(), operation, source: source.into() }
}

fn confirmed(zone: &ZoneId, provider: &'static str, actual: &str) -> Result<(), VendorsError> {
    actual.trim_end_matches('.').eq_ignore_ascii_case(zone.domain.as_ref()).then_some(()).ok_or_else(|| VendorsError::Domain { provider, zone: zone.clone(), actual: actual.to_owned() })
}

pub(crate) fn absolute(name: &str) -> Result<Name, hickory_resolver::proto::ProtoError> { Name::from_ascii(name).and_then(|name| name.append_domain(&Name::root())) }

fn relative(name: &Name, apex: &Name) -> Result<String, hickory_resolver::proto::ProtoError> {
    if name == apex {
        Ok("@".to_owned())
    } else {
        Name::from_labels(name.iter().take(name.iter().len().saturating_sub(apex.iter().len()))).map(|name| name.to_ascii().trim_end_matches('.').to_owned())
    }
}

async fn external(zone: &ZoneId) -> Result<Observation, VendorsError> {
    let resolver = crate::http::resolver().map_err(failed(zone, "open the system DNS resolver"))?;
    let name = absolute(zone.domain.as_ref()).map_err(failed(zone, "read the DNS name"))?;
    let response = resolver.ns_lookup(name.clone()).await.map_err(failed(zone, "resolve NS records"))?;
    let names = response.answers().iter().filter_map(|record| match &record.data {
        RData::NS(server) if record.name == name => Some(server.0.to_ascii()),
        _ => None,
    });
    Ok(observed(zone, Authority::External, None, names))
}

pub async fn observe(zone: &Zone, accounts: &Accounts) -> Result<Observation, VendorsError> { BoundZone::connect(zone, accounts).await.map(|zone| zone.observation) }

pub struct BoundZone {
    observation: Observation,
    zone: Zone,
    target: Option<Target>,
}

impl fmt::Debug for BoundZone {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.observation.fmt(out) }
}

impl BoundZone {
    pub async fn connect(zone: &Zone, accounts: &Accounts) -> Result<Self, VendorsError> {
        let accounts = accounts.scope(zone.credential_scope());
        let token = || accounts.token(zone.credential().ok_or_else(|| VendorsError::Credential { zone: zone.id().clone() })?, zone.id());
        let (observation, target) = match zone {
            Zone::External { id } => (external(id).await?, None),
            Zone::Cloudflare(zone) => {
                let (observation, driver) = cloudflare::open(zone, token()?).await?;
                (observation, Some(Target::Cloudflare(driver)))
            }
            Zone::Digitalocean(zone) => {
                let (observation, driver) = digitalocean::open(&zone.id, accounts.digitalocean(&zone.id)?).await?;
                (observation, Some(Target::Digitalocean(driver)))
            }
            Zone::Aws(zone) => {
                let config = accounts.aws(zone.region.as_deref().unwrap_or("us-east-1"), &zone.id).await?;
                let (observation, driver) = aws::aws(zone, config).await?;
                (observation, Some(Target::Aws(driver)))
            }
            Zone::Google(zone) => {
                let (observation, driver) = google::google(zone, accounts.google(&zone.id).await?).await?;
                (observation, Some(Target::Google(driver)))
            }
            Zone::Azure(zone) => {
                let (observation, driver) = azure::azure(zone, accounts.azure(&zone.id).await?).await?;
                (observation, Some(Target::Azure(driver)))
            }
        };
        Ok(Self { observation, zone: zone.clone(), target })
    }

    pub const fn observation(&self) -> &Observation { &self.observation }
}

// --- [DRIVERS] -------------------------------------------------------------------------

use records::{Entry, Live, observations, unchanged};

trait Driver {
    type Native;
    const CONCURRENCY: Concurrency;

    async fn records(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Live<Self::Native>>, VendorsError>;
    async fn change(&self, edits: &[Edit], live: Vec<Live<Self::Native>>, owner: &str) -> Result<Vec<ChangeId>, VendorsError>;

    async fn inspect(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Entry>, VendorsError> { self.records(keys).await.map(|live| observations(&live)) }

    async fn apply(&self, keys: &BTreeSet<RecordKey>, basis: &[Entry], edits: &[Edit], owner: &str) -> Result<Receipt, VendorsError> {
        let live = self.records(keys).await?;
        unchanged(basis, &live)?;
        let changes = match edits {
            [] => Vec::new(),
            edits => self.change(edits, live, owner).await?,
        };
        Ok(Receipt { changes })
    }
}

enum Target {
    Cloudflare(cloudflare::Driver),
    Digitalocean(digitalocean::Driver),
    Aws(aws::Aws),
    Google(google::Google),
    Azure(azure::Azure),
}

macro_rules! dispatch {
    ($target:expr, $driver:ident => $operation:expr) => {
        match $target {
            Target::Cloudflare($driver) => $operation,
            Target::Digitalocean($driver) => $operation,
            Target::Aws($driver) => $operation,
            Target::Google($driver) => $operation,
            Target::Azure($driver) => $operation,
        }
    };
}

impl Target {
    const fn concurrency(&self) -> Concurrency {
        const fn mode<D: Driver>(_: &D) -> Concurrency { D::CONCURRENCY }
        dispatch!(self, driver => mode(driver))
    }

    async fn inspect(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Entry>, VendorsError> { dispatch!(self, driver => driver.inspect(keys).await) }

    async fn apply(&self, keys: &BTreeSet<RecordKey>, basis: &[Entry], edits: &[Edit], owner: &str) -> Result<Receipt, VendorsError> {
        dispatch!(self, driver => driver.apply(keys, basis, edits, owner).await)
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod aws;
mod azure;
pub(crate) mod cloudflare;
mod digitalocean;
mod google;
mod propagation;
pub(crate) mod records;
mod zones;
