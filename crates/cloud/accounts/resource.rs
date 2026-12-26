use core::future::ready;

use futures::{StreamExt, TryStreamExt, stream::BoxStream};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::errors::ProviderError;
use crate::provider::{Company, Provider};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [IDENTITIES]

#[derive(Debug, Clone)]
pub struct SecretVersion<T> {
    pub value: T,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Identity {
    pub id: String,
    pub immutable: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Recorded {
    pub identity: Identity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<NativeScope>,
}

impl Recorded {
    #[must_use]
    pub fn same_resource(&self, provider: Provider, other: &Self) -> bool {
        is_same(provider, &self.identity.id, &other.identity.id)
            && is_same(provider, &self.identity.immutable, &other.identity.immutable)
            && self.account.as_ref().zip(other.account.as_ref()).is_none_or(|(left, right)| is_same(provider, left, right))
            && self.scope.as_ref().zip(other.scope.as_ref()).is_none_or(|(left, right)| left.provider == right.provider && left.contains(provider, &right.location))
    }

    #[must_use]
    pub fn matches<T>(&self, provider: Provider, account: Option<&str>, found: &Observation<T>) -> bool {
        self.account.as_deref().is_none_or(|expected| account == Some(expected))
            && self.scope.as_ref().is_none_or(|scope| scope.contains(provider, &found.location))
            && found.is(provider, &self.identity)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct NativeScope {
    pub provider: String,
    pub location: Location,
}

impl NativeScope {
    #[must_use]
    pub fn contains(&self, provider: Provider, location: &Location) -> bool { self.provider == provider.to_string() && self.location.contains(provider, location) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Owner {
    Request(Uuid),
    Other(String),
}

impl Owner {
    pub const KEY: &str = "owning-request";

    pub const NOBODY: Uuid = Uuid::nil();

    #[must_use]
    pub fn among<Key: AsRef<str>, Mark: AsRef<str>>(marks: impl IntoIterator<Item = (Key, Mark)>) -> Option<Self> {
        marks.into_iter().find(|(key, _)| key.as_ref() == Self::KEY).map(|(_, mark)| mark.as_ref().to_owned().into())
    }

    #[must_use]
    pub fn inscribed(text: &str) -> Option<Self> { Self::among(text.split_whitespace().filter_map(|word| word.split_once('='))) }

    #[must_use]
    pub fn inscribe(text: Option<&str>, request: Uuid) -> String {
        let words = text.unwrap_or_default().split_whitespace().filter(|word| word.split_once('=').is_none_or(|(key, _)| key != Self::KEY));
        words.chain([format!("{}={request}", Self::KEY).as_str()]).join(" ")
    }

    #[must_use]
    pub fn name(kind: &str, request: Uuid) -> String { format!("{kind}-{}", request.simple()) }

    #[must_use]
    pub fn named(kind: &str, name: &str) -> Option<Self> { name.strip_prefix(kind)?.strip_prefix('-')?.parse().ok().map(Self::Request) }

    #[must_use]
    pub fn is_nobody(&self) -> bool { *self == Self::Request(Self::NOBODY) }

    #[must_use]
    pub const fn request(&self) -> Option<Uuid> {
        match self {
            Self::Request(request) => Some(*request),
            Self::Other(_) => None,
        }
    }
}

impl From<String> for Owner {
    fn from(mark: String) -> Self { mark.parse().map_or(Self::Other(mark), Self::Request) }
}

// --- [LOOKUPS]

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Lookup<'resource> {
    Id(&'resource str),
    Owner(Uuid),
}

impl Lookup<'_> {
    pub async fn select<T>(self, provider: Provider, rows: Discovery<'_, T>) -> Result<Option<Observation<T>>, ProviderError> {
        let matching = rows.try_filter(|found| {
            ready(match self {
                Self::Id(id) => is_same(provider, &found.identity.id, id),
                Self::Owner(owner) => found.is_owned_by(owner),
            })
        });
        provider.unique(self, matching.take(2).try_collect::<Vec<_>>().await?)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct Location {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
}

impl Location {
    #[must_use]
    pub fn region(&self, provider: Provider) -> Option<&str> {
        self.region.as_deref().or_else(|| self.zone.as_deref().filter(|_| provider == Provider::Google)?.rsplit_once('-').map(|(region, _)| region))
    }

    #[must_use]
    pub fn contains(&self, provider: Provider, other: &Self) -> bool {
        [(self.region(provider), other.region(provider)), (self.zone.as_deref(), other.zone.as_deref())]
            .into_iter()
            .all(|pair| !matches!(pair, (Some(selected), Some(observed)) if !is_same(provider, selected, observed)))
    }
}

// --- [OBSERVATIONS]

pub type Discovery<'scope, T> = BoxStream<'scope, Result<Observation<T>, ProviderError>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Observation<T> {
    pub identity: Identity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub location: Location,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<Owner>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    pub observed: T,
}

impl<T> Observation<T> {
    #[must_use]
    pub fn new(id: impl Into<String>, immutable: impl Into<String>, owner: Option<Owner>, ready: bool, observed: T) -> Self {
        Self { identity: Identity { id: id.into(), immutable: immutable.into() }, name: None, location: Location::default(), owner, revision: None, ready, failure: None, observed }
    }

    #[must_use]
    pub fn map<U>(self, describe: impl FnOnce(T) -> U) -> Observation<U> { Observation { observed: describe(self.observed), ..self } }

    #[must_use]
    pub fn without_released_mark(self) -> Self { Self { owner: self.owner.filter(|owner| !owner.is_nobody()), ..self } }

    #[must_use]
    pub fn is(&self, provider: Provider, held: &Identity) -> bool { is_same(provider, &self.identity.id, &held.id) && is_same(provider, &self.identity.immutable, &held.immutable) }

    #[must_use]
    pub fn is_owned_by(&self, owner: Uuid) -> bool { self.owning_request() == Some(owner) }

    #[must_use]
    pub fn owning_request(&self) -> Option<Uuid> { self.owner.as_ref()?.request() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn is_same(provider: Provider, left: &str, right: &str) -> bool {
    match provider {
        Provider::Azure => {
            let [left, right] = [left, right].map(|text| text.bytes().filter(|byte| *byte != b' ').map(|byte| byte.to_ascii_lowercase()));
            left.eq(right)
        }
        Provider::Other(Company { ignores_case: true, .. }) => left.eq_ignore_ascii_case(right),
        _ => left == right,
    }
}
