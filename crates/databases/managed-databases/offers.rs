use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(any(feature = "aws", feature = "azure"))]
use futures::{Stream, TryStreamExt};
use itertools::Itertools;
use serde::Serialize;
use zirbana_accounts::{Provider, ProviderError};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "google")]
pub mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Offers {
    #[cfg(feature = "aws")]
    Aws(Box<aws::Offers>),
    #[cfg(feature = "azure")]
    Azure(azure::Offers),
    #[cfg(feature = "digitalocean")]
    Digitalocean(digitalocean::Offers),
    #[cfg(feature = "google")]
    Google(google::Offers),
}

impl Offers {
    pub async fn read(&self, size: &str, major: Option<NonZero<u16>>) -> Result<Offer, ProviderError> {
        let offer = match self {
            #[cfg(feature = "aws")]
            Self::Aws(offers) => offers.read(size, major).await,
            #[cfg(feature = "azure")]
            Self::Azure(offers) => offers.read(size).await,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(offers) => offers.read(size).await,
            #[cfg(feature = "google")]
            Self::Google(offers) => offers.read(size, major).await,
        }?;
        let unlisted = match major {
            _ if offer.versions.is_empty() => Some("No available PostgreSQL versions confirmed".to_owned()),
            Some(version) if !offer.versions.iter().any(|listed| major_version(listed) == Some(version)) => Some(format!("PostgreSQL {version} is not listed for {size}")),
            Some(_) | None => None,
        };
        Ok(Offer { warnings: offer.warnings.into_iter().chain(unlisted).collect(), ..offer })
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    pub versions: BTreeSet<String>,
    pub zones: BTreeSet<String>,
    pub storage: BTreeSet<String>,
    pub high_availability: Option<bool>,
    pub replicas: Option<bool>,
    pub memory_bytes: Option<u64>,
    pub vcpus: Option<u32>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, Parameter>,
    pub warnings: Vec<String>,
}

impl fmt::Display for Offer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PostgreSQL")?;
        [("versions", &self.versions), ("zones", &self.zones), ("storage", &self.storage)]
            .into_iter()
            .filter(|(_, values)| !values.is_empty())
            .try_for_each(|(name, values)| write!(formatter, ", {name} [{}]", values.iter().format(", ")))?;
        self.vcpus.iter().try_for_each(|count| write!(formatter, ", {count} vCPUs"))?;
        self.memory_bytes.iter().try_for_each(|bytes| write!(formatter, ", {bytes} bytes"))?;
        self.high_availability.iter().try_for_each(|enabled| write!(formatter, ", high availability {enabled}"))?;
        self.replicas.iter().try_for_each(|enabled| write!(formatter, ", read replicas {enabled}"))?;
        self.warnings.iter().try_for_each(|warning| write!(formatter, "\n  warning: {warning}"))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Parameter {
    pub kind: Option<String>,
    pub versions: BTreeSet<String>,
    pub allowed_strings: BTreeSet<String>,
    pub allowed_integers: BTreeSet<i64>,
    pub minimum: Option<i64>,
    pub maximum: Option<i64>,
    pub restart_required: Option<bool>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn major_version(name: &str) -> Option<NonZero<u16>> { name.split(['.', '_', '-']).next()?.parse().ok() }

fn not_offered(provider: Provider, size: &str, location: &str) -> ProviderError {
    ProviderError::Configuration { provider, resource: format!("PostgreSQL {size} in {location}"), reason: "the provider lists no offer of this size there" }
}

#[cfg(any(feature = "aws", feature = "azure"))]
async fn collect_until_failure<T, E>(rows: impl Stream<Item = Result<T, E>>) -> (Vec<T>, Option<E>) {
    let mut rows = core::pin::pin!(rows);
    let mut values = Vec::new();
    loop {
        match rows.try_next().await {
            Ok(Some(row)) => values.push(row),
            Ok(None) => break (values, None),
            Err(failure) => break (values, Some(failure)),
        }
    }
}
