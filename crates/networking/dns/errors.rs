use core::{error, fmt, time::Duration};

use reqwest::StatusCode;
use zirbana_accounts::{Operation, ProviderError};

use crate::{propagation::Propagation, records::RecordKey};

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
    #[error("the provider made a part of the plan, and another change failed: {source}{}", fmt::from_fn(|lines| completed.iter().try_for_each(|key| write!(lines, "\n{key} is as planned"))))]
    Partial { completed: Vec<RecordKey>, operations: Vec<Operation>, source: Box<Self> },
}

impl DnsError {
    pub(crate) fn protocol<E>(operation: impl fmt::Display) -> impl Fn(E) -> Self
    where E: Into<Box<dyn error::Error + Send + Sync>> {
        move |source| Self::Protocol { operation: operation.to_string(), source: source.into() }
    }

    pub(crate) fn refused(subject: impl fmt::Display, reason: &'static str) -> Self { Self::Refused { subject: subject.to_string(), reason } }

    pub(crate) fn unsupported(key: &RecordKey) -> Self { Self::refused(key, "the provider does not support the record set") }

    #[must_use]
    pub const fn is_rejected(&self) -> bool {
        match self {
            Self::Provider(source) => source.is_rejected(),
            Self::Protocol { .. } | Self::Refused { .. } => true,
            Self::Stale(_) | Self::Unconfirmed { .. } | Self::Partial { .. } => false,
        }
    }

    #[must_use]
    pub fn status(&self) -> Option<StatusCode> { self.provider_error()?.status() }

    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Unconfirmed { after, .. } => *after,
            other => other.provider_error()?.retry_after(),
        }
    }

    fn provider_error(&self) -> Option<&ProviderError> {
        match self {
            Self::Provider(source) => Some(source),
            Self::Partial { source, .. } => source.provider_error(),
            Self::Protocol { .. } | Self::Refused { .. } | Self::Stale(_) | Self::Unconfirmed { .. } => None,
        }
    }
}
