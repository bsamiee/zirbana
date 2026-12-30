use core::{fmt, num::NonZero};
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::ByteSize;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use zirbana_accounts::{ProviderError, Refusal, Supplier};
use zirbana_costs::prices::Estimate;

use crate::servers::{Engine, Server, major_version};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;
#[cfg(feature = "neon")]
mod neon;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Terms<'input> {
    pub engine: Engine,
    pub size: &'input str,
    pub tier: Option<&'input str>,
    pub major: Option<NonZero<u16>>,
    pub oldest_major: Option<NonZero<u16>> = None,
    pub admits: bool = false,
    pub at: Timestamp,
}

#[async_trait]
pub trait Catalog: Supplier<Server> {
    async fn lookup(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError>;
}

impl dyn Catalog + '_ {
    pub async fn offer(&self, terms: &Terms<'_>) -> Result<Offer, ProviderError> {
        let Terms { engine, size, major, oldest_major, .. } = terms;
        let unavailable = || {
            let region = self.location().region.as_deref().unwrap_or("the account");
            self.provider().refuse(format_args!("{engine} {size} in {region}"), Refusal::Unsupported("the provider lists no offer of this size there"))
        };
        self.capabilities().engines.contains(engine).ok_or_else(unavailable)?;
        let offer = self.lookup(terms).await?.ok_or_else(unavailable)?;
        let version_restriction = offer.versions.as_ref().and_then(|versions| match major {
            _ if versions.is_empty() => Some(Restriction::Unversioned),
            Some(major) if !versions.iter().any(|version| major_version(version) == Some(*major)) => Some(Restriction::Unlisted { major: *major }),
            _ => None,
        });
        let ordered = major.or_else(|| offer.default_major()).zip(*oldest_major);
        let outdated = ordered.filter(|(major, oldest)| major < oldest).map(|(major, oldest)| Restriction::Outdated { major, oldest });
        let unreported = offer.high_availability.is_none().then(|| format!("High availability support differs or is unreported for {size}"));
        Ok(Offer { notes: offer.notes.into_iter().chain(unreported).collect(), restrictions: offer.restrictions.into_iter().chain(version_restriction).chain(outdated).collect(), ..offer })
    }
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    pub engine: Engine,
    pub versions: Option<BTreeSet<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_major: Option<NonZero<u16>> = None,
    pub zones: BTreeSet<String> = BTreeSet::new(),
    pub storage: BTreeSet<String> = BTreeSet::new(),
    pub high_availability: Option<bool> = None,
    pub replicas: Option<bool> = None,
    pub memory_bytes: Option<u64> = None,
    pub vcpus: Option<u32> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<BTreeSet<String>> = None,
    #[serde(flatten)]
    pub estimate: Estimate,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String> = Vec::new(),
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub restrictions: Vec<Restriction> = Vec::new(),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Restriction {
    #[display("no version of the engine is available")]
    Unversioned,
    #[display("version {major} is not listed for this size")]
    Unlisted { major: NonZero<u16> },
    #[display("version {major} is too old, as {oldest} is the first one that is supported")]
    Outdated { major: NonZero<u16>, oldest: NonZero<u16> },
    #[display("{reason}")]
    Restricted { reason: String },
}

impl Offer {
    #[must_use]
    pub fn default_major(&self) -> Option<NonZero<u16>> { self.default_major.or_else(|| self.versions.iter().flatten().filter_map(|version| major_version(version)).max()) }
}

impl fmt::Display for Offer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.engine)?;
        [("versions", self.versions.as_ref()), ("zones", Some(&self.zones)), ("storage", Some(&self.storage))]
            .into_iter()
            .filter_map(|(name, values)| Some((name, values.filter(|values| !values.is_empty())?)))
            .try_for_each(|(name, values)| write!(formatter, ", {name} [{}]", values.iter().format(", ")))?;
        self.vcpus.iter().try_for_each(|count| write!(formatter, ", {count} vCPUs"))?;
        self.memory_bytes.iter().try_for_each(|bytes| write!(formatter, ", {} memory", ByteSize(*bytes)))?;
        self.high_availability.iter().try_for_each(|enabled| write!(formatter, ", high availability {enabled}"))?;
        self.replicas.iter().try_for_each(|enabled| write!(formatter, ", read replicas {enabled}"))?;
        self.extensions.iter().try_for_each(|extensions| write!(formatter, ", {} extensions", extensions.len()))?;
        write!(formatter, ", {}", self.estimate)?;
        self.notes.iter().try_for_each(|note| write!(formatter, "\n  note: {note}"))?;
        self.restrictions.iter().try_for_each(|restriction| write!(formatter, "\n  restriction: {restriction}"))
    }
}
