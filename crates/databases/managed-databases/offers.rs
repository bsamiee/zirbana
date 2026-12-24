use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::{Provider, Refusal};
use zirbana_accounts::{ProviderError, Scope};
use zirbana_costs::prices::Price;

use crate::servers::Engine;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Terms<'input> {
    pub engine: Engine,
    pub size: &'input str,
    pub tier: Option<&'input str>,
    pub major: Option<NonZero<u16>>,
    pub at: Timestamp,
}

#[async_trait]
pub trait Catalog: Scope {
    async fn list(&self, terms: &Terms<'_>) -> Result<Offer, ProviderError>;
}

impl dyn Catalog + '_ {
    pub async fn offer(&self, terms: &Terms<'_>) -> Result<Offer, ProviderError> {
        let offer = self.list(terms).await?;
        let (engine, size) = (terms.engine, terms.size);
        let unlisted = match terms.major {
            _ if offer.versions.is_empty() => Some(format!("No available {engine} versions confirmed")),
            Some(version) if !offer.versions.iter().any(|listed| major_version(listed) == Some(version)) => Some(format!("{engine} {version} is not listed for {size}")),
            Some(_) | None => None,
        };
        Ok(Offer { warnings: offer.warnings.into_iter().chain(unlisted).collect(), ..offer })
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    pub engine: Engine,
    pub versions: BTreeSet<String>,
    pub zones: BTreeSet<String>,
    pub storage: BTreeSet<String>,
    pub high_availability: Option<bool>,
    pub replicas: Option<bool>,
    pub memory_bytes: Option<u64>,
    pub vcpus: Option<u32>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, Parameter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<BTreeSet<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub prices: Vec<Price>,
    pub warnings: Vec<String>,
}

impl Offer {
    #[must_use]
    pub const fn new(engine: Engine) -> Self {
        Self {
            engine,
            versions: BTreeSet::new(),
            zones: BTreeSet::new(),
            storage: BTreeSet::new(),
            high_availability: None,
            replicas: None,
            memory_bytes: None,
            vcpus: None,
            parameters: BTreeMap::new(),
            extensions: None,
            prices: Vec::new(),
            warnings: Vec::new(),
        }
    }

    #[must_use]
    pub fn latest_major(&self) -> Option<NonZero<u16>> { self.versions.iter().filter_map(|version| major_version(version)).max() }
}

impl fmt::Display for Offer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.engine)?;
        [("versions", &self.versions), ("zones", &self.zones), ("storage", &self.storage)]
            .into_iter()
            .filter(|(_, values)| !values.is_empty())
            .try_for_each(|(name, values)| write!(formatter, ", {name} [{}]", values.iter().format(", ")))?;
        self.vcpus.iter().try_for_each(|count| write!(formatter, ", {count} vCPUs"))?;
        self.memory_bytes.iter().try_for_each(|bytes| write!(formatter, ", {bytes} bytes"))?;
        self.high_availability.iter().try_for_each(|enabled| write!(formatter, ", high availability {enabled}"))?;
        self.replicas.iter().try_for_each(|enabled| write!(formatter, ", read replicas {enabled}"))?;
        self.extensions.iter().try_for_each(|extensions| write!(formatter, ", {} extensions", extensions.len()))?;
        self.prices.iter().try_for_each(|price| write!(formatter, ", {price}"))?;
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

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
fn not_offered(provider: Provider, terms: &Terms<'_>, location: &str) -> ProviderError {
    provider.refuse(format_args!("{} {} in {location}", terms.engine, terms.size), Refusal::Unsupported("the provider lists no offer of this size there"))
}
