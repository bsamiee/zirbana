use core::{error, fmt};

use reqwest::StatusCode;
use zirbana_accounts::ProviderError;

#[cfg(feature = "reconciliation")]
use crate::changes::ChangeId;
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
    #[error("DNS zone {0} is absent from the selected account")]
    MissingZone(String),
    #[error("DNS zone {0} is already present in the selected account")]
    OccupiedZone(String),
    #[error("record set {0} has another owner or was changed elsewhere")]
    Conflict(RecordKey),
    #[error("{0} changed after planning")]
    Stale(String),
    #[error("record set {0} is missing its provider identity or data")]
    Incomplete(RecordKey),
    #[cfg(feature = "reconciliation")]
    #[error("the provider finished {count} DNS changes before an error: {source}", count = completed.len())]
    Partial { completed: Vec<ChangeId>, source: Box<Self> },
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
            #[cfg(feature = "reconciliation")]
            Self::Partial { .. } => false,
            _ => true,
        }
    }

    #[must_use]
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Provider(source) => source.status(),
            #[cfg(feature = "reconciliation")]
            Self::Partial { source, .. } => source.status(),
            _ => None,
        }
    }
}
