use core::time::Duration;
use core::{error, fmt};

use reqwest::StatusCode;
use zirbana_accounts::{Operation, ProviderError};

use crate::records::RecordKey;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DnsError {
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error("could not {operation}: {source}")]
    Protocol { operation: &'static str, source: Box<dyn error::Error + Send + Sync> },
    #[error("{subject} is refused: {reason}")]
    Refused { subject: String, reason: &'static str },
    #[error("{0} changed after planning")]
    Stale(String),
    #[error("name servers did not answer with the records of {zone} before the deadline")]
    Unconfirmed { zone: String, after: Option<Duration> },
    #[error("the provider made {completed} requests of the plan before an error: {source}")]
    Partial { completed: usize, operations: Vec<Operation>, source: Box<Self> },
}

impl DnsError {
    pub(crate) fn protocol<E>(operation: &'static str) -> impl Fn(E) -> Self
    where E: Into<Box<dyn error::Error + Send + Sync>> {
        move |source| Self::Protocol { operation, source: source.into() }
    }

    pub(crate) fn refused(subject: impl fmt::Display, reason: &'static str) -> Self { Self::Refused { subject: subject.to_string(), reason } }

    pub(crate) fn unsupported(key: &RecordKey) -> Self { Self::refused(key, "the provider does not support the record set") }

    #[must_use]
    pub const fn rejected(&self) -> bool {
        match self {
            Self::Provider(source) => source.rejected(),
            Self::Partial { .. } | Self::Unconfirmed { .. } => false,
            Self::Protocol { .. } | Self::Refused { .. } | Self::Stale(_) => true,
        }
    }

    #[must_use]
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Provider(source) => source.status(),
            Self::Partial { source, .. } => source.status(),
            Self::Protocol { .. } | Self::Refused { .. } | Self::Stale(_) | Self::Unconfirmed { .. } => None,
        }
    }
}
