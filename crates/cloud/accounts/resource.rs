use core::{fmt::Debug, future::ready};
use std::borrow::Cow;

use futures::{StreamExt, TryStreamExt, stream::BoxStream};
use itertools::Itertools;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use uuid::Uuid;

use crate::comparison::{Comparison, SyncStatus};
use crate::errors::{ProviderError, Refusal};
use crate::provider::{Provider, is_same};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const UNOWNED: Refusal = Refusal::Invalid("changing it needs its recorded owner");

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

impl Identity {
    fn matches(&self, provider: Provider, other: &Self) -> bool { is_same(provider, &self.id, &other.id) && is_same(provider, &self.immutable, &other.immutable) }

    pub fn confirm<T>(&self, provider: Provider, current: Option<Observation<T>>) -> Result<Observation<T>, ProviderError> {
        let current = current.ok_or_else(|| provider.refuse(&self.id, Refusal::Absent))?;
        current.is(provider, self).then_some(current).ok_or_else(|| provider.refuse(&self.id, Refusal::Replaced))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ObjectReference {
    pub kind: Cow<'static, str>,
    pub identity: Identity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<NativeScope>,
}

impl ObjectReference {
    #[must_use]
    pub const fn new<T: Resource>(identity: Identity, owner: Option<Uuid>) -> Self { Self { kind: Cow::Borrowed(T::KIND), identity, owner, account: None, scope: None } }

    #[must_use]
    pub fn is_of<T: Resource>(&self) -> bool { self.kind == T::KIND }

    #[must_use]
    pub fn same_resource(&self, provider: Provider, other: &Self) -> bool {
        self.kind == other.kind
            && self.identity.matches(provider, &other.identity)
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
    pub fn parse(mark: &str) -> Option<Self> { Some(mark.parse().map_or_else(|_| Self::Other(mark.to_owned()), Self::Request)).filter(|owner| !owner.is_nobody()) }

    #[must_use]
    pub fn among<Key: AsRef<str>, Mark: AsRef<str>>(marks: impl IntoIterator<Item = (Key, Mark)>) -> Option<Self> { Self::among_or(marks, || None) }

    #[must_use]
    pub fn among_or<Key: AsRef<str>, Mark: AsRef<str>>(marks: impl IntoIterator<Item = (Key, Mark)>, unmarked: impl FnOnce() -> Option<Self>) -> Option<Self> {
        let mut owners = marks.into_iter().filter(|(key, _)| key.as_ref() == Self::KEY).map(|(_, mark)| Self::parse(mark.as_ref()));
        owners.next().map_or_else(unmarked, |first| first.or_else(|| owners.flatten().next()))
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

    fn is_nobody(&self) -> bool { *self == Self::Request(Self::NOBODY) }

    #[must_use]
    pub const fn request(&self) -> Option<Uuid> {
        match self {
            Self::Request(request) => Some(*request),
            Self::Other(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ownership {
    Writable,
    ReadOnly,
    Unrecorded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Holder {
    #[display("this project")]
    Project,
    #[display("another project through request {_0}")]
    Another(Uuid),
    #[display("{_0:?}")]
    Other(String),
    #[display("nobody")]
    Nobody,
    #[display("an owner the provider does not record")]
    Unrecorded,
}

impl Holder {
    pub(crate) fn of(owner: Option<&Owner>, ownership: Ownership, recorded: impl FnOnce(Option<Uuid>) -> bool) -> Self {
        match owner {
            Some(Owner::Other(mark)) => Self::Other(mark.clone()),
            None if ownership == Ownership::Writable => Self::Nobody,
            _ if recorded(owner.and_then(Owner::request)) => Self::Project,
            Some(Owner::Request(request)) => Self::Another(*request),
            None => Self::Unrecorded,
        }
    }

    #[must_use]
    pub const fn adoption(&self) -> SyncStatus {
        match self {
            Self::Project | Self::Unrecorded => SyncStatus::Synced,
            Self::Nobody => SyncStatus::OutOfSync,
            Self::Another(_) | Self::Other(_) => SyncStatus::Refused(Refusal::Foreign),
        }
    }
}

// --- [RESOURCES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fixed(!);

impl From<Fixed> for &'static str {
    fn from(change: Fixed) -> Self { match change.0 {} }
}

impl Serialize for Fixed {
    fn serialize<S>(&self, _: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        match self.0 {}
    }
}

pub trait Resource: Debug + Send + Sync + Sized + 'static {
    type Request<'input>: Clone + Debug + Send + Sync;
    type Change<'input>: Debug + Send + Sync;
    type Capabilities: Copy + Debug + Default + Send + Sync + 'static = ();

    const KIND: &'static str;
    const MANAGED: &'static [&'static str] = &[];

    #[must_use]
    fn native_account(&self) -> Option<&str> { None }

    fn compare(found: &Observation<Self>, change: &Self::Change<'_>, provider: Provider, capabilities: Self::Capabilities) -> Comparison;

    #[must_use]
    fn removal(_: &Observation<Self>) -> SyncStatus { SyncStatus::OutOfSync }

    #[must_use]
    fn remainder(_: &Observation<Self>) -> Value { Value::Bool(true) }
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
        Self {
            identity: Identity { id: id.into(), immutable: immutable.into() },
            name: None,
            location: Location::default(),
            owner: owner.filter(|owner| !owner.is_nobody()),
            revision: None,
            ready,
            failure: None,
            observed,
        }
    }

    #[must_use]
    pub fn map<U>(self, describe: impl FnOnce(T) -> U) -> Observation<U> { Observation { observed: describe(self.observed), ..self } }

    #[must_use]
    pub fn is(&self, provider: Provider, identity: &Identity) -> bool { self.identity.matches(provider, identity) }

    pub fn confirm<U>(&self, provider: Provider, current: Option<Observation<U>>) -> Result<Observation<U>, ProviderError> {
        let current = self.identity.confirm(provider, current)?;
        (current.owner == self.owner).then_some(current).ok_or_else(|| provider.refuse(&self.identity.id, Refusal::Foreign))
    }

    #[must_use]
    pub const fn is_pending(&self) -> bool { !self.ready && self.failure.is_none() }

    #[must_use]
    pub fn is_owned_by(&self, owner: Uuid) -> bool { self.owning_request() == Some(owner) }

    #[must_use]
    pub fn owning_request(&self) -> Option<Uuid> { self.owner.as_ref()?.request() }
}

impl<T: Resource> Observation<T> {
    #[must_use]
    pub fn in_scope(&self, provider: Provider, account: Option<&str>, scope: Option<&NativeScope>) -> bool {
        scope.is_none_or(|scope| scope.contains(provider, &self.location)) && account.zip(self.observed.native_account()).is_none_or(|(expected, supplied)| expected == supplied)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Provider {
    pub fn owner<T>(self, found: &Observation<T>) -> Result<Uuid, ProviderError> { found.owning_request().ok_or_else(|| self.refuse(&found.identity.id, UNOWNED)) }
}
