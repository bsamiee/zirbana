use core::time::Duration;

use serde::{Deserialize, Serialize};

use crate::errors::ProviderError;
use crate::operations::Operation;
use crate::provider::Provider;
use crate::resource::{Observation, Ownership};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [GUARANTEES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guarantees {
    pub ownership: Ownership,
    pub idempotency: Idempotency,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Idempotency {
    Token { valid: Duration },
    Name,
    None,
}

impl Idempotency {
    #[must_use]
    pub fn repeats(self, elapsed: Duration) -> bool {
        match self {
            Self::Token { valid } => elapsed < valid,
            Self::Name => true,
            Self::None => false,
        }
    }
}

// --- [ORDERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    pub id: Option<String>,
    pub operation: Option<Operation>,
}

impl Submission {
    #[must_use]
    pub fn new(id: impl Into<String>, operation: impl Into<Option<Operation>>) -> Self { Self { id: Some(id.into()), operation: operation.into() } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recovery<T> {
    Object(Observation<T>),
    Candidate(Observation<T>),
    Absent(Idempotency),
}

impl<T> Recovery<T> {
    pub fn object(self, provider: Provider) -> Result<Option<Observation<T>>, ProviderError> {
        match self {
            Self::Object(found) => Ok(Some(found)),
            Self::Candidate(found) => Err(unproven(provider, &found)),
            Self::Absent(_) => Ok(None),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unproven<T>(provider: Provider, found: &Observation<T>) -> ProviderError {
    provider.refuse(&found.identity.id, "it exists as ordered, and its supplier does not say who ordered it. Confirm its identity and adopt it")
}
