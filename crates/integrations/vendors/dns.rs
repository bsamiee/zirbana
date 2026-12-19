use core::{error, fmt};
use std::collections::BTreeSet;

use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::{Name, RData};
use itertools::Itertools;
use serde::Serialize;
use sysexits::ExitCode;
use zirbana_document::{Zone, ZoneId};

use crate::{Accounts, VendorsError, causes};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Serialize, derive_more::Display)]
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
    Google { project: String, zone: String },
    #[display("Azure DNS resource {resource}")]
    Azure { resource: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Private,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Observation {
    pub domain: String,
    #[serde(flatten)]
    pub authority: Authority,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<Visibility>,
    pub name_servers: BTreeSet<String>,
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

async fn external(zone: &ZoneId) -> Result<Observation, LookupError> {
    let resolver = TokioResolver::builder_tokio().map_err(failed(zone, "read the system DNS resolver configuration"))?.build().map_err(failed(zone, "open the system DNS resolver"))?;
    let name = Name::from_ascii(format!("{}.", zone.domain)).map_err(failed(zone, "read the DNS name"))?;
    let response = resolver.ns_lookup(name.clone()).await.map_err(failed(zone, "resolve NS records"))?;
    let names = response.answers().iter().filter_map(|record| match &record.data {
        RData::NS(server) if record.name == name => Some(server.0.to_ascii()),
        _ => None,
    });
    Ok(observed(zone, Authority::External, None, names))
}

pub async fn observe(zone: &Zone, accounts: &Accounts<'_>) -> Result<Observation, LookupError> {
    let token = || accounts.token(zone.credential().ok_or_else(|| LookupError::Credential { zone: zone.id().clone() })?, zone.id()).map_err(LookupError::from);
    match zone {
        Zone::External(zone) => external(&zone.id).await,
        Zone::Cloudflare(zone) => cloudflare::observe(zone, token()?).await,
        Zone::Digitalocean(zone) => digitalocean::observe(&zone.id, token()?).await,
        Zone::Aws(zone) => managed::aws(zone, accounts.aws(zone.region.as_deref().unwrap_or("us-east-1"), &zone.id).await?).await,
        Zone::Google(zone) => managed::google(zone, accounts.google(&zone.id).await?).await,
        Zone::Azure(zone) => managed::azure(zone, accounts.azure(&zone.id).await?).await,
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod cloudflare;
mod digitalocean;
mod managed;
