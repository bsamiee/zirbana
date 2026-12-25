use core::time::Duration;
use core::{error, fmt};

use itertools::Itertools;
use reqwest::StatusCode;
use zirbana_accounts::{Operation, ProviderError};

use crate::propagation::Propagation;
use crate::records::RecordKey;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DnsError {
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error("could not {operation}: {source}")]
    Protocol { operation: String, source: Box<dyn error::Error + Send + Sync> },
    #[error("{subject} is refused: {reason}")]
    Refused { subject: String, reason: &'static str },
    #[error("{0} changed after planning")]
    Stale(String),
    #[error("the name servers of {zone} do not answer as published yet{}", fmt::from_fn(|lines| unproven.iter().try_for_each(|seen| write!(lines, "\n{seen}"))))]
    Unconfirmed { zone: String, after: Option<Duration>, unproven: Vec<Propagation> },
    #[error("{}, and another change failed: {source}", fmt::from_fn(|line| match standing.as_slice() {
        [] => line.write_str("the provider made a part of the plan"),
        keys => write!(line, "the provider made {} as planned", keys.iter().format(", ")),
    }))]
    Partial { standing: Vec<RecordKey>, operations: Vec<Operation>, source: Box<Self> },
}

impl DnsError {
    pub(crate) fn protocol<E>(operation: impl fmt::Display) -> impl Fn(E) -> Self
    where E: Into<Box<dyn error::Error + Send + Sync>> {
        move |source| Self::Protocol { operation: operation.to_string(), source: source.into() }
    }

    pub(crate) fn refused(subject: impl fmt::Display, reason: &'static str) -> Self { Self::Refused { subject: subject.to_string(), reason } }

    pub(crate) fn unsupported(key: &RecordKey) -> Self { Self::refused(key, "the provider does not support the record set") }

    #[must_use]
    pub const fn rejected(&self) -> bool {
        match self {
            Self::Provider(source) => source.rejected(),
            Self::Protocol { .. } | Self::Refused { .. } => true,
            Self::Stale(_) | Self::Unconfirmed { .. } | Self::Partial { .. } => false,
        }
    }

    #[must_use]
    pub fn status(&self) -> Option<StatusCode> { self.answered()?.status() }

    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> { if let Self::Unconfirmed { after, .. } = self { *after } else { self.answered()?.retry_after() } }

    fn answered(&self) -> Option<&ProviderError> {
        match self {
            Self::Provider(source) => Some(source),
            Self::Partial { source, .. } => source.answered(),
            Self::Protocol { .. } | Self::Refused { .. } | Self::Stale(_) | Self::Unconfirmed { .. } => None,
        }
    }
}
