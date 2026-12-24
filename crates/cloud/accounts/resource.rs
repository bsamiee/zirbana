use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::provider::{Operation, Provider};

// --- [TYPES] ---------------------------------------------------------------------------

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

    #[must_use]
    pub fn is(&self, provider: Provider, id: &str, immutable: &str) -> bool { is_same(provider, &self.identity.id, id) && is_same(provider, &self.identity.immutable, immutable) }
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
