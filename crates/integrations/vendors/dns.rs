use core::{error, fmt};
use std::collections::BTreeSet;

use hickory_resolver::TokioResolver;
use itertools::Itertools;
pub use propagation::{Answer, AuthorityEvidence, Propagation, propagation, withdrawal};
pub use records::{Challenge, ChangeId, ChangeStatus, Concurrency, Edit, Name, Plan, RData, Receipt, RecordError, RecordKey, RecordSet, RecordType, Ttl, challenge, plan, resume};
use serde::{Deserialize, Serialize};
use sysexits::ExitCode;
use zirbana_document::dns::Zone;
use zirbana_document::identity::ZoneId;
pub use zones::{PublicZone, ZoneAction, ZoneIntent, ZonePlan, ZoneReceipt};

use crate::account::Accounts;
use crate::error::{VendorsError, causes};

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

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum LookupError {
    #[error(transparent)]
    Vendor(#[from] VendorsError),
    #[error("could not {operation} for `{zone}`: {}", causes(source.as_ref()))]
    Read { zone: ZoneId, operation: &'static str, source: Box<dyn error::Error + Send + Sync> },
    #[error("{provider} returned domain `{actual}` for `{zone}`")]
    Domain { provider: &'static str, zone: ZoneId, actual: String },
    #[error("{provider} returned no {field} for `{zone}`")]
    Unreported { provider: &'static str, zone: ZoneId, field: &'static str },
    #[error("{provider} returned locator `{actual}` for `{zone}`, where `{expected}` was requested")]
    Locator { provider: &'static str, zone: ZoneId, expected: String, actual: String },
    #[error("Cloudflare returned {count} zones for `{zone}`{scope}", scope = account.as_ref().map_or_else(String::new, |account| format!(" in account `{account}`")))]
    CloudflareZones { zone: ZoneId, account: Option<String>, count: usize },
    #[error("credential selection could not supply the fields for `{zone}`")]
    Credential { zone: ZoneId },
}

impl From<&LookupError> for ExitCode {
    fn from(value: &LookupError) -> Self {
        match value {
            LookupError::Vendor(source) => Self::from(source),
            LookupError::Read { .. } => Self::Unavailable,
            LookupError::Domain { .. } | LookupError::Locator { .. } | LookupError::CloudflareZones { .. } => Self::DataErr,
            LookupError::Unreported { .. } => Self::Protocol,
            LookupError::Credential { .. } => Self::Config,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn observed(zone: &ZoneId, authority: Authority, visibility: Option<Visibility>, names: impl IntoIterator<Item = impl AsRef<str>>) -> Observation {
    let name_servers = names.into_iter().map(|name| name.as_ref().trim_end_matches('.').to_ascii_lowercase()).collect();
    Observation { domain: zone.domain.to_string(), authority, visibility, name_servers }
}

fn failed<E: Into<Box<dyn error::Error + Send + Sync>>>(zone: &ZoneId, operation: &'static str) -> impl FnOnce(E) -> LookupError {
    move |source| LookupError::Read { zone: zone.clone(), operation, source: source.into() }
}

fn confirmed(zone: &ZoneId, provider: &'static str, actual: &str) -> Result<(), LookupError> {
    actual.trim_end_matches('.').eq_ignore_ascii_case(zone.domain.as_ref()).then_some(()).ok_or_else(|| LookupError::Domain { provider, zone: zone.clone(), actual: actual.to_owned() })
}

fn absolute(name: &str) -> Result<Name, hickory_resolver::proto::ProtoError> { Name::from_ascii(name).and_then(|name| name.append_domain(&Name::root())) }

fn relative(name: &Name, apex: &Name) -> Result<String, hickory_resolver::proto::ProtoError> {
    match name == apex {
        true => Ok("@".to_owned()),
        false => Name::from_labels(name.iter().take(name.iter().len().saturating_sub(apex.iter().len()))).map(|name| name.to_ascii().trim_end_matches('.').to_owned()),
    }
}

async fn external(zone: &ZoneId) -> Result<Observation, LookupError> {
    let resolver = TokioResolver::builder_tokio().map_err(failed(zone, "read the system DNS resolver configuration"))?.build().map_err(failed(zone, "open the system DNS resolver"))?;
    let name = absolute(zone.domain.as_ref()).map_err(failed(zone, "read the DNS name"))?;
    let response = resolver.ns_lookup(name.clone()).await.map_err(failed(zone, "resolve NS records"))?;
    let names = response.answers().iter().filter_map(|record| match &record.data {
        RData::NS(server) if record.name == name => Some(server.0.to_ascii()),
        _ => None,
    });
    Ok(observed(zone, Authority::External, None, names))
}

pub async fn observe(zone: &Zone, accounts: &Accounts<'_>) -> Result<Observation, LookupError> {
    BoundZone::connect(zone, accounts).await.map(|zone| zone.observation)
}

pub struct BoundZone<'token> {
    observation: Observation,
    target: Option<Target<'token>>,
}

impl fmt::Debug for BoundZone<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.observation.fmt(out) }
}

impl<'token> BoundZone<'token> {
    pub async fn connect(zone: &Zone, accounts: &Accounts<'token>) -> Result<Self, LookupError> {
        let accounts = accounts.scope(zone.credential_scope());
        let token = || accounts.token(zone.credential().ok_or_else(|| LookupError::Credential { zone: zone.id().clone() })?, zone.id()).map_err(LookupError::from);
        match zone {
            Zone::External { id } => Ok(Self { observation: external(id).await?, target: None }),
            Zone::Cloudflare(zone) => Self::cloudflare(zone, token()?).await,
            Zone::Digitalocean(zone) => Self::digitalocean(&zone.id, token()?).await,
            Zone::Aws(zone) => Self::route53(zone, accounts.aws(zone.region.as_deref().unwrap_or("us-east-1"), &zone.id).await?).await,
            Zone::Google(zone) => Self::cloud_dns(zone, accounts.google(&zone.id).await?).await,
            Zone::Azure(zone) => Self::azure(zone, accounts.azure(&zone.id).await?).await,
        }
    }

    pub async fn cloudflare(zone: &zirbana_document::dns::CloudflareZone, token: &'token str) -> Result<Self, LookupError> {
        let (observation, target) = cloudflare::open(zone, token).await?;
        Ok(Self { observation, target: Some(Target::Cloudflare(target)) })
    }

    pub async fn digitalocean(zone: &ZoneId, token: &str) -> Result<Self, LookupError> {
        let (observation, target) = digitalocean::open(zone, token).await?;
        Ok(Self { observation, target: Some(Target::Digitalocean(target)) })
    }

    pub async fn route53(zone: &zirbana_document::dns::Route53Zone, config: aws_types::SdkConfig) -> Result<Self, LookupError> {
        let (observation, target) = aws::aws(zone, config).await?;
        Ok(Self { observation, target: Some(Target::Aws(target)) })
    }

    pub async fn cloud_dns(zone: &zirbana_document::dns::GoogleDnsZone, credential: google_cloud_auth::credentials::Credentials) -> Result<Self, LookupError> {
        let (observation, target) = google::google(zone, credential).await?;
        Ok(Self { observation, target: Some(Target::Google(target)) })
    }

    pub async fn azure(zone: &zirbana_document::dns::AzureDnsZone, manager: &crate::azure::ResourceManager) -> Result<Self, LookupError> {
        let (observation, target) = azure::azure(zone, manager).await?;
        Ok(Self { observation, target: Some(Target::Azure(target)) })
    }

    pub fn observation(&self) -> &Observation { &self.observation }
}

// --- [DRIVERS] -------------------------------------------------------------------------

use records::{Entry, Live, observations, unchanged};

trait Driver {
    type Native;
    const CONCURRENCY: Concurrency;

    async fn records(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Live<Self::Native>>, RecordError>;
    async fn change(&self, edits: &[Edit], live: Vec<Live<Self::Native>>, owner: &str) -> Result<Vec<ChangeId>, RecordError>;

    async fn inspect(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Entry>, RecordError> { self.records(keys).await.map(|live| observations(&live)) }

    async fn apply(&self, keys: &BTreeSet<RecordKey>, basis: &[Entry], edits: &[Edit], owner: &str) -> Result<Receipt, RecordError> {
        let live = self.records(keys).await?;
        unchanged(basis, &live)?;
        let changes = match edits {
            [] => Vec::new(),
            edits => self.change(edits, live, owner).await?,
        };
        Ok(Receipt { changes })
    }
}

enum Target<'token> {
    Cloudflare(cloudflare::Driver<'token>),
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

impl Target<'_> {
    fn concurrency(&self) -> Concurrency {
        fn mode<D: Driver>(_: &D) -> Concurrency { D::CONCURRENCY }
        dispatch!(self, driver => mode(driver))
    }

    async fn inspect(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Entry>, RecordError> { dispatch!(self, driver => driver.inspect(keys).await) }

    async fn apply(&self, keys: &BTreeSet<RecordKey>, basis: &[Entry], edits: &[Edit], owner: &str) -> Result<Receipt, RecordError> {
        dispatch!(self, driver => driver.apply(keys, basis, edits, owner).await)
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod cloudflare;
mod digitalocean;
pub mod edge;
mod aws;
mod azure;
mod google;
mod propagation;
mod records;
mod zones;
