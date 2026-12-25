use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use bytesize::ByteSize;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use zirbana_accounts::{ProviderError, Refusal, Scope};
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

#[derive(Debug, Clone)]
pub struct Terms<'input> {
    pub engine: Engine,
    pub size: &'input str,
    pub tier: Option<&'input str>,
    pub major: Option<NonZero<u16>>,
    pub nodes: Option<NonZero<u32>>,
    pub at: Timestamp,
}

#[async_trait]
pub trait Catalog: Scope {
    fn engines(&self) -> &'static [Engine] { &[Engine::Postgres] }

    async fn list(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError>;
}

impl dyn Catalog + '_ {
    pub async fn offer(&self, terms: &Terms<'_>) -> Result<Offer, ProviderError> {
        let Terms { engine, size, major, .. } = terms;
        let listed = if self.engines().contains(engine) { self.list(terms).await? } else { None };
        let region = self.location().region.as_deref().unwrap_or("the account");
        let unsupported = || self.provider().refuse(format_args!("{engine} {size} in {region}"), Refusal::Unsupported("the provider lists no offer of this size there"));
        let offer = listed.ok_or_else(unsupported)?;
        let versions = match major {
            _ if offer.versions.is_empty() => Some(format!("No available {engine} versions confirmed")),
            Some(major) if !offer.versions.iter().any(|version| major_version(version) == Some(*major)) => Some(format!("{engine} {major} is not listed for {size}")),
            _ => None,
        };
        let unknown = [versions, offer.high_availability.is_none().then(|| format!("High availability support differs or is unreported for {size}"))];
        Ok(Offer { warnings: offer.warnings.into_iter().chain(unknown.into_iter().flatten()).collect(), ..offer })
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    pub engine: Engine,
    pub versions: BTreeSet<String>,
    pub zones: BTreeSet<String> = BTreeSet::new(),
    pub storage: BTreeSet<String> = BTreeSet::new(),
    pub high_availability: Option<bool> = None,
    pub replicas: Option<bool> = None,
    pub memory_bytes: Option<u64> = None,
    pub vcpus: Option<u32> = None,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, Parameter> = BTreeMap::new(),
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<BTreeSet<String>> = None,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub prices: Vec<Price> = Vec::new(),
    pub warnings: Vec<String>,
}

impl Offer {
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
        self.memory_bytes.iter().try_for_each(|bytes| write!(formatter, ", {} memory", ByteSize(*bytes)))?;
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
