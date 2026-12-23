use core::error;

use hickory_resolver::proto::rr::Name;
use reqwest::StatusCode;
use zirbana_accounts::{Provider, ProviderError};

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
    #[error("DNS zone {0} is managed outside the selected providers")]
    External(String),
    #[error("DNS zone {0} is absent from the selected account")]
    MissingZone(String),
    #[error("DNS zone {0} needs an explicit provider account for creation")]
    MissingZoneAccount(String),
    #[error("DNS zone {0} is already present in the selected account")]
    OccupiedZone(String),
    #[error("more than one zone of the selected account serves {0}")]
    AmbiguousZone(String),
    #[error("{provider} returned zone `{actual}` where `{expected}` was requested")]
    OtherZone { provider: Provider, expected: String, actual: String },
    #[error("the zone serving {0} changed after planning")]
    ZoneChanged(String),
    #[error("the record set above {0} is empty")]
    Empty(Name),
    #[error("record set {0} has conflicting values")]
    Mixed(RecordKey),
    #[error("record set {0} occurs more than once")]
    Duplicate(RecordKey),
    #[error("the zone's provider does not support record set {0}")]
    Unsupported(RecordKey),
    #[error("record set {0} is outside the selected zone")]
    OutsideZone(RecordKey),
    #[error("record set {0} has another owner or was changed elsewhere")]
    Conflict(RecordKey),
    #[error("record set {0} changed after planning")]
    Stale(RecordKey),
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
