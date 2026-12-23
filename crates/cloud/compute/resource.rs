use core::fmt::Debug;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use crate::disks::Disk;
use crate::machines::{Instance, MachineIdentity};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait(?Send)]
pub trait Scope: Debug + Send + Sync {
    fn provider(&self) -> Provider;

    async fn instance(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Instance>>, ProviderError>;

    async fn disk(&self, _: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> { Ok(None) }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub id: String,
    pub immutable: String,
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Lookup<'resource> {
    Id(&'resource str),
    Owner(Uuid),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation<T> {
    pub identity: Identity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub ready: bool,
    pub observed: T,
}

impl<T> Observation<T> {
    #[must_use]
    pub fn map<U>(self, describe: impl FnOnce(T) -> U) -> Observation<U> {
        let Self { identity, owner, revision, ready, observed } = self;
        Observation { identity, owner, revision, ready, observed: describe(observed) }
    }

    #[must_use]
    pub fn new(id: impl Into<String>, immutable: impl Into<String>, owner: Option<Uuid>, ready: bool, observed: T) -> Self {
        Self { identity: Identity { id: id.into(), immutable: immutable.into() }, owner, revision: None, ready, observed }
    }

    fn is(&self, provider: Provider, id: &str, immutable: &str) -> bool { is_same(provider, &self.identity.id, id) && is_same(provider, &self.identity.immutable, immutable) }

    pub(crate) async fn remove(&self, provider: Provider, found: Option<Self>, delete: impl AsyncFnOnce(Self) -> Result<Option<Operation>, ProviderError>) -> Result<Submission, ProviderError> {
        let Identity { id, immutable } = &self.identity;
        let owner = self.owner.ok_or_else(|| ProviderError::configuration(provider, id, "deleting it requires its recorded owner"))?;
        let operation = match found {
            Some(found) => delete(recorded(provider, Some(found), (id, immutable), Some(owner))?).await?,
            None => None,
        };
        Ok(Submission::new(id, operation))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    pub id: Option<String>,
    pub operation: Option<Operation>,
}

impl Submission {
    #[must_use]
    pub fn new(id: impl Into<String>, operation: impl Into<Option<Operation>>) -> Self { Self { id: Some(id.into()), operation: operation.into() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn is_same(provider: Provider, left: &str, right: &str) -> bool {
    match provider {
        Provider::Azure => left.eq_ignore_ascii_case(right),
        _ => left == right,
    }
}

pub(crate) fn recorded<T>(provider: Provider, found: Option<Observation<T>>, (id, immutable): (&str, &str), owner: Option<Uuid>) -> Result<Observation<T>, ProviderError> {
    let refused = |reason| ProviderError::configuration(provider, id, reason);
    let found = found.ok_or_else(|| refused("it does not exist"))?;
    found.is(provider, id, immutable).ok_or_else(|| refused("it no longer has its recorded identity"))?;
    (found.owner == owner).then_some(found).ok_or_else(|| refused("it has another owner"))
}

pub(crate) fn claimable<T>(provider: Provider, found: Option<Observation<T>>, (id, immutable): (&str, &str), owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> {
    match found {
        Some(found) if found.owner == Some(owner) && found.is(provider, id, immutable) => Ok(None),
        found => recorded(provider, found, (id, immutable), None).map(Some),
    }
}

pub(crate) async fn holder(scope: &dyn Scope, machine: MachineIdentity<'_>) -> Result<Observation<Instance>, ProviderError> {
    recorded(scope.provider(), scope.instance(Lookup::Id(machine.id)).await?, (machine.id, machine.immutable), machine.owner)
}
