use core::{cmp::Ordering, fmt::Debug, future::ready};
use std::borrow::Cow;

use futures::{StreamExt, TryStreamExt, stream::BoxStream};
use itertools::Itertools;
use serde::de::value::{Error, StrDeserializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::comparison::{Comparison, SyncStatus};
use crate::errors::{ProviderError, Refusal};
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [IDENTITIES]

#[derive(Debug, Clone)]
pub struct SecretVersion<T> {
    pub value: T,
    pub version: Option<String>,
}

#[cfg(any(feature = "aws-secrets", feature = "azure-key-vault", feature = "google-secrets"))]
impl<T> SecretVersion<T> {
    pub(crate) fn of(provider: Provider, name: &str, value: Option<T>, version: Option<String>) -> Result<Self, ProviderError> {
        value.map(|value| Self { value, version }).ok_or_else(|| ProviderError::Unusable { provider, defect: "no secret value", resource: name.to_owned() })
    }
}

#[derive(Debug, Clone, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Identity {
    pub id: String,
    pub immutable: String,
}

impl PartialEq for Identity {
    fn eq(&self, other: &Self) -> bool { self.id.eq_ignore_ascii_case(&other.id) && self.immutable.eq_ignore_ascii_case(&other.immutable) }
}

impl Ord for Identity {
    fn cmp(&self, other: &Self) -> Ordering {
        let [left, right] = [self, other].map(|Self { id, immutable }| [id, immutable].map(|name| name.to_ascii_lowercase()));
        left.cmp(&right)
    }
}

impl PartialOrd for Identity {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) }
}

impl Identity {
    pub fn has_id(&self, id: &str) -> bool { [&self.id, &self.immutable].into_iter().any(|native| native.eq_ignore_ascii_case(id)) }

    pub fn confirm<T>(&self, provider: Provider, current: Option<Observation<T>>) -> Result<Observation<T>, ProviderError> {
        let current = current.ok_or_else(|| provider.refuse(&self.id, Refusal::Absent))?;
        (current.identity == *self).then_some(current).ok_or_else(|| provider.refuse(&self.id, Refusal::Replaced))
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
    pub const fn new<T: Resource>(identity: Identity, owner: Option<Uuid>) -> Self { Self { kind: Cow::Borrowed(T::KIND), identity, owner, account: None, scope: None } }

    pub fn is_of<T: Resource>(&self) -> bool { self.kind == T::KIND }

    pub fn same_resource(&self, other: &Self) -> bool {
        (&self.kind, &self.identity) == (&other.kind, &other.identity)
            && self.account.as_ref().zip(other.account.as_ref()).is_none_or(|(left, right)| left == right)
            && self.scope.as_ref().zip(other.scope.as_ref()).is_none_or(|(left, right)| left.provider == right.provider && left.location.contains(&right.location))
    }

    pub fn matches<T>(&self, provider: Provider, account: Option<&str>, found: &Observation<T>) -> bool {
        self.account.as_deref().is_none_or(|expected| account == Some(expected)) && self.scope.as_ref().is_none_or(|scope| scope.contains(provider, &found.location)) && found.identity == self.identity
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct NativeScope {
    pub provider: String,
    pub location: Location,
}

impl NativeScope {
    pub fn contains(&self, provider: Provider, location: &Location) -> bool { self.provider == provider.name() && self.location.contains(location) }

    pub fn supplier(&self) -> String { Provider::deserialize(StrDeserializer::<Error>::new(&self.provider)).map_or_else(|_| self.provider.clone(), |provider| provider.to_string()) }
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

    pub fn parse(mark: &str) -> Option<Self> { Some(mark.parse().map_or_else(|_| Self::Other(mark.to_owned()), Self::Request)).filter(|owner| !owner.is_nobody()) }

    pub fn among<Key: AsRef<str>, Mark: AsRef<str>>(marks: impl IntoIterator<Item = (Key, Mark)>) -> Option<Self> { Self::among_or(marks, || None) }

    pub fn among_or<Key: AsRef<str>, Mark: AsRef<str>>(marks: impl IntoIterator<Item = (Key, Mark)>, unmarked: impl FnOnce() -> Option<Self>) -> Option<Self> {
        let mut owners = marks.into_iter().filter(|(key, _)| key.as_ref() == Self::KEY).map(|(_, mark)| Self::parse(mark.as_ref()));
        owners.next().map_or_else(unmarked, |first| first.or_else(|| owners.flatten().next()))
    }

    pub fn inscribed(text: &str) -> Option<Self> { Self::among(text.split_whitespace().filter_map(|word| word.split_once('='))) }

    pub fn inscribe(text: Option<&str>, request: Uuid) -> String {
        let words = text.unwrap_or_default().split_whitespace().filter(|word| word.split_once('=').is_none_or(|(key, _)| key != Self::KEY));
        words.chain([format!("{}={request}", Self::KEY).as_str()]).join(" ")
    }

    pub fn name(kind: &str, request: Uuid) -> String { format!("{kind}-{}", request.simple()) }

    pub fn named(kind: &str, name: &str) -> Option<Self> { name.strip_prefix(kind)?.strip_prefix('-')?.parse().ok().map(Self::Request) }

    fn is_nobody(&self) -> bool { *self == Self::Request(Self::NOBODY) }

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

    pub const fn adoption(&self) -> SyncStatus {
        match self {
            Self::Project | Self::Unrecorded => SyncStatus::Synced,
            Self::Nobody => SyncStatus::OutOfSync,
            Self::Another(_) | Self::Other(_) => SyncStatus::Refused(Refusal::Foreign),
        }
    }
}

// --- [RESOURCES]

pub trait Resource: Debug + Send + Serialize + Sync + Sized + 'static {
    type Request<'input>: Clone + Debug + Send + Sync;
    type Change<'input>: Debug + Send + Serialize + Sync = !;
    type Capabilities: Copy + Debug + Default + Send + Sync + 'static = ();

    const KIND: &'static str;
    const MANAGED: &'static [&'static str] = &[];

    fn native_account(&self) -> Option<&str> { None }

    fn name<'input>(_: &Self::Request<'input>) -> Option<&'input str> { None }

    fn review(_: &Self::Request<'_>, _: Provider, _: Self::Capabilities) -> Result<(), ProviderError> { Ok(()) }

    fn completion<'input>(_: &Self::Request<'input>) -> Option<Self::Change<'input>> { None }

    fn compare(_: &Observation<Self>, _: &Self::Change<'_>, _: Self::Capabilities) -> Comparison { Comparison::default() }

    fn removal(found: &Observation<Self>) -> SyncStatus {
        match found.condition {
            Condition::Leaving => SyncStatus::Progressing,
            Condition::Ready | Condition::Pending | Condition::Failed(_) => SyncStatus::OutOfSync,
        }
    }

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
                Self::Id(id) => found.identity.id.eq_ignore_ascii_case(id),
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
    pub region: Option<String> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<String> = None,
}

impl Location {
    pub fn contains(&self, other: &Self) -> bool {
        let places = [(&self.region, &other.region), (&self.zone, &other.zone)];
        places.into_iter().all(|(selected, observed)| selected.as_ref().zip(observed.as_ref()).is_none_or(|(selected, observed)| selected == observed))
    }
}

// --- [OBSERVATIONS]

pub type Discovery<'scope, T> = BoxStream<'scope, Result<Observation<T>, ProviderError>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display(rename_all = "kebab-case")]
#[serde(rename_all = "kebab-case")]
pub enum Condition {
    Ready,
    Pending,
    Leaving,
    #[display("failed: {_0}")]
    Failed(String),
}

impl From<bool> for Condition {
    fn from(is_ready: bool) -> Self { if is_ready { Self::Ready } else { Self::Pending } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[schemars(rename = "Observed{T}")]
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
    pub condition: Condition,
    pub observed: T,
}

impl<T> Observation<T> {
    pub fn new(id: impl Into<String>, immutable: impl Into<String>, owner: Option<Owner>, condition: Condition, observed: T) -> Self {
        Self {
            identity: Identity { id: id.into(), immutable: immutable.into() },
            name: None,
            location: Location::default(),
            owner: owner.filter(|owner| !owner.is_nobody()),
            revision: None,
            condition,
            observed,
        }
    }

    pub fn map<U>(self, describe: impl FnOnce(T) -> U) -> Observation<U> { Observation { observed: describe(self.observed), ..self } }

    pub fn confirm<U>(&self, provider: Provider, current: Option<Observation<U>>) -> Result<Observation<U>, ProviderError> {
        let current = self.identity.confirm(provider, current)?;
        (current.owner == self.owner).then_some(current).ok_or_else(|| provider.refuse(&self.identity.id, Refusal::Foreign))
    }

    pub const fn is_ready(&self) -> bool { matches!(self.condition, Condition::Ready) }

    pub const fn is_pending(&self) -> bool { matches!(self.condition, Condition::Pending | Condition::Leaving) }

    pub fn failure(&self) -> Option<&str> { if let Condition::Failed(reason) = &self.condition { Some(reason) } else { None } }

    pub fn is_owned_by(&self, owner: Uuid) -> bool { self.owning_request() == Some(owner) }

    pub fn owning_request(&self) -> Option<Uuid> { self.owner.as_ref()?.request() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Provider {
    pub fn owner<T>(self, found: &Observation<T>) -> Result<Uuid, ProviderError> { found.owning_request().ok_or_else(|| self.refuse(&found.identity.id, Refusal::UNOWNED)) }
}
