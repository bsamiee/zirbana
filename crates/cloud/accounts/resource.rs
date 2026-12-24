use core::fmt::Debug;
use core::future::ready;
use core::time::Duration;
use std::borrow::Cow;

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal};
use crate::provider::{Operation, Progress, Provider};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBSERVATIONS]

pub type Discovery<'scope, T> = BoxStream<'scope, Result<Observation<T>, ProviderError>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub id: String,
    pub immutable: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recorded {
    pub identity: Identity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(from = "String", into = "String")]
pub enum Owner {
    Request(Uuid),
    Other(String),
}

impl Owner {
    pub const KEY: &str = "owning-request";

    #[must_use]
    pub fn among<'mark>(marks: impl IntoIterator<Item = (&'mark str, &'mark str)>) -> Option<Self> { marks.into_iter().find(|(key, _)| *key == Self::KEY).map(|(_, value)| value.into()) }
}

impl From<&str> for Owner {
    fn from(mark: &str) -> Self { mark.parse().map_or_else(|_| Self::Other(mark.to_owned()), Self::Request) }
}

impl From<String> for Owner {
    fn from(mark: String) -> Self { mark.parse().map_or(Self::Other(mark), Self::Request) }
}

impl From<Owner> for String {
    fn from(owner: Owner) -> Self { owner.to_string() }
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Lookup<'resource> {
    Id(&'resource str),
    Owner(Uuid),
}

impl<'resource> Lookup<'resource> {
    #[must_use]
    pub fn name(self, kind: &str) -> Cow<'resource, str> {
        match self {
            Self::Id(name) => Cow::Borrowed(name),
            Self::Owner(owner) => Cow::Owned(format!("{kind}-{}", owner.simple())),
        }
    }

    pub async fn select<T>(self, provider: Provider, rows: Discovery<'_, T>) -> Result<Option<Observation<T>>, ProviderError> {
        let matching = rows.try_filter(|found| ready(!matches!(self, Self::Owner(owner) if !found.is_owned_by(owner))));
        provider.unique(self, matching.try_collect::<Vec<_>>().await?)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(default)]
pub struct Location {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
}

impl Location {
    #[must_use]
    pub fn contains(&self, provider: Provider, other: &Self) -> bool {
        [(&self.region, &other.region), (&self.zone, &other.zone)].into_iter().all(|pair| !matches!(pair, (Some(selected), Some(observed)) if !is_same(provider, selected, observed)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    pub fn map<U>(self, describe: impl FnOnce(T) -> U) -> Observation<U> {
        let Self { identity, name, location, owner, revision, ready, failure, observed } = self;
        Observation { identity, name, location, owner, revision, ready, failure, observed: describe(observed) }
    }

    #[must_use]
    pub fn new(id: impl Into<String>, immutable: impl Into<String>, owner: Option<Owner>, ready: bool, observed: T) -> Self {
        Self { identity: Identity { id: id.into(), immutable: immutable.into() }, name: None, location: Location::default(), owner, revision: None, ready, failure: None, observed }
    }

    #[must_use]
    pub fn is(&self, provider: Provider, held: &Identity) -> bool { is_same(provider, &self.identity.id, &held.id) && is_same(provider, &self.identity.immutable, &held.immutable) }

    #[must_use]
    pub fn is_owned_by(&self, owner: Uuid) -> bool { self.owner == Some(Owner::Request(owner)) }
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    pub id: Option<String>,
    pub operation: Option<Operation>,
}

impl Submission {
    #[must_use]
    pub fn new(id: impl Into<String>, operation: impl Into<Option<Operation>>) -> Self { Self { id: Some(id.into()), operation: operation.into() } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Replay {
    Token { valid: Duration },
    Name,
    Mark,
    Never,
}

impl Replay {
    #[must_use]
    pub fn repeats(self, elapsed: Duration) -> bool {
        match self {
            Self::Token { valid } => elapsed < valid,
            Self::Name => true,
            Self::Mark | Self::Never => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Standing {
    Settled,
    Underway,
    Differs,
    Refused(Refusal),
}

pub trait Resource: Debug + Send + Sync + Sized + 'static {
    type Request<'input>: Send;
    type Change<'input>: Debug + Send + Sync;

    fn compare(found: &Observation<Self>, change: &Self::Change<'_>, provider: Provider) -> Standing;

    #[must_use]
    fn removal(_: &Observation<Self>) -> Standing { Standing::Differs }
}

#[derive(Debug, Serialize)]
pub struct Adoption<T, Change> {
    pub resource: Observation<T>,
    pub fields: Vec<(Change, Standing)>,
    pub unrecorded: Vec<Unrecorded>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "lowercase")]
pub enum Unrecorded {
    Owner,
    Revision,
}

// --- [SUPPLIERS]

#[async_trait]
pub trait Scope: Debug + Send + Sync {
    fn provider(&self) -> Provider;

    fn location(&self) -> &Location;

    async fn account(&self) -> Result<Option<String>, ProviderError>;

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError>;
}

#[async_trait]
pub trait Supplier<T: Resource>: Scope {
    fn list(&self) -> Discovery<'_, T>;

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError>;

    fn replay(&self) -> Replay;

    async fn create(&self, request: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError>;

    fn marks(&self) -> bool { true }

    async fn mark(&self, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        Err(self.provider().refuse(&found.identity.id, Refusal::Unsupported("the provider records no owner on it")))
    }

    async fn apply(&self, found: &Observation<T>, _: &T::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        Err(self.provider().refuse(&found.identity.id, Refusal::Unsupported("the provider has no change for it")))
    }

    async fn delete(&self, found: &Observation<T>, request: Uuid) -> Result<Option<Operation>, ProviderError>;
}

impl<T: Resource> dyn Supplier<T> + '_ {
    pub fn discover(&self) -> Discovery<'_, T> {
        let within = |found: &Observation<T>| self.location().contains(self.provider(), &found.location);
        self.list().try_filter(move |found| ready(within(found))).boxed()
    }

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> {
        match self.find(lookup).await? {
            Some(found) if matches!(lookup, Lookup::Owner(owner) if !found.is_owned_by(owner)) => Err(self.provider().refuse(lookup, Refusal::Foreign)),
            Some(found) if !self.location().contains(self.provider(), &found.location) => Err(self.provider().refuse(lookup, "it is outside the selected region or zone")),
            found => Ok(found),
        }
    }

    pub async fn require(&self, held: &Recorded) -> Result<Observation<T>, ProviderError> { self.recorded(held).await?.ok_or_else(|| self.provider().refuse(&held.identity.id, Refusal::Absent)) }

    #[must_use]
    pub fn owns(&self, found: &Observation<T>, owner: Option<Uuid>) -> bool {
        match (&found.owner, owner) {
            (Some(Owner::Request(mark)), Some(owner)) => *mark == owner,
            (None, owner) => owner.is_none() || !self.marks(),
            (Some(_), _) => false,
        }
    }

    pub async fn adoption<'input>(&self, id: &str, changes: Vec<T::Change<'input>>) -> Result<Option<Adoption<T, T::Change<'input>>>, ProviderError> {
        let found = self.read(Lookup::Id(id)).await?;
        Ok(found.map(|resource| {
            let compared = |change| {
                let standing = T::compare(&resource, &change, self.provider());
                (change, standing)
            };
            let fields = changes.into_iter().map(compared).collect();
            let unrecorded = [(!self.marks()).then_some(Unrecorded::Owner), resource.revision.is_none().then_some(Unrecorded::Revision)].into_iter().flatten().collect();
            Adoption { resource, fields, unrecorded }
        }))
    }

    pub async fn adopt(&self, held: &Recorded) -> Result<Submission, ProviderError> {
        let owner = self.owner(held)?;
        let found = self.read(Lookup::Id(&held.identity.id)).await?.ok_or_else(|| self.provider().refuse(&held.identity.id, Refusal::Absent))?;
        let operation = match &found.owner {
            _ if !found.is(self.provider(), &held.identity) => return Err(self.provider().refuse(&held.identity.id, Refusal::Replaced)),
            Some(mark) if *mark != Owner::Request(owner) => return Err(self.provider().refuse(&held.identity.id, Refusal::Foreign)),
            None if self.marks() => self.mark(&found, owner).await?,
            Some(_) | None => None,
        };
        Ok(Submission::new(&held.identity.id, operation))
    }

    pub async fn change(&self, held: &Recorded, change: &T::Change<'_>, request: Uuid) -> Result<Submission, ProviderError> {
        self.owner(held)?;
        let found = self.require(held).await?;
        let operation = match T::compare(&found, change, self.provider()) {
            Standing::Settled | Standing::Underway => None,
            Standing::Differs => self.apply(&found, change, request).await?,
            Standing::Refused(refusal) => return Err(self.provider().refuse(&held.identity.id, refusal)),
        };
        Ok(Submission::new(&held.identity.id, operation))
    }

    pub async fn remove(&self, held: &Recorded, request: Uuid) -> Result<Submission, ProviderError> {
        self.owner(held)?;
        let operation = match self.recorded(held).await? {
            None => None,
            Some(found) => match T::removal(&found) {
                Standing::Settled | Standing::Underway => None,
                Standing::Differs => self.delete(&found, request).await?,
                Standing::Refused(refusal) => return Err(self.provider().refuse(&held.identity.id, refusal)),
            },
        };
        Ok(Submission::new(&held.identity.id, operation))
    }

    async fn recorded(&self, held: &Recorded) -> Result<Option<Observation<T>>, ProviderError> {
        match self.read(Lookup::Id(&held.identity.id)).await? {
            Some(found) if !found.is(self.provider(), &held.identity) => Err(self.provider().refuse(&held.identity.id, Refusal::Replaced)),
            Some(found) if !self.owns(&found, held.owner) => Err(self.provider().refuse(&held.identity.id, Refusal::Foreign)),
            found => Ok(found),
        }
    }

    fn owner(&self, held: &Recorded) -> Result<Uuid, ProviderError> { held.owner.ok_or_else(|| self.provider().refuse(&held.identity.id, "changing it needs its recorded owner")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn is_same(provider: Provider, left: &str, right: &str) -> bool {
    match provider {
        Provider::Azure => left.eq_ignore_ascii_case(right),
        _ => left == right,
    }
}
