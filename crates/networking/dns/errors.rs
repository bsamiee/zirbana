use core::time::Duration;
use core::{error, fmt};
use std::borrow::Cow;

use itertools::Itertools;
use reqwest::StatusCode;
use zirbana_accounts::{Operation, Progress, ProviderError};

use crate::propagation::Propagation;
use crate::records::RecordKey;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DnsError {
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error("could not {operation}: {source}")]
    Protocol { operation: Cow<'static, str>, source: Box<dyn error::Error + Send + Sync> },
    #[error("could not {operation}: {source}")]
    Exchange { operation: Cow<'static, str>, source: Box<dyn error::Error + Send + Sync> },
    #[error("{subject} is refused: {reason}")]
    Refused { subject: String, reason: &'static str },
    #[error("{0} changed after planning")]
    Stale(String),
    #[error("{} did not finish the change of {zone}{}", operations.iter().format(", "), fmt::from_fn(|line| match progress {
        Progress::Awaiting(reason) | Progress::Failed { reason } => write!(line, ": {reason}"),
        Progress::Pending { .. } | Progress::Finished | Progress::Expired => Ok(()),
    }))]
    Unfinished { zone: String, operations: Vec<Operation>, progress: Progress },
    #[error("the name servers of {zone} do not answer as published yet{}", fmt::from_fn(|lines| unproven.iter().try_for_each(|seen| write!(lines, "\n{seen}"))))]
    Unconfirmed { zone: String, unproven: Vec<Propagation> },
    #[error("the provider made {completed} changes of the plan, and another failed: {source}")]
    Partial { completed: usize, operations: Vec<Operation>, source: Box<Self> },
}

impl DnsError {
    pub(crate) fn protocol<E>(operation: impl Into<Cow<'static, str>>) -> impl Fn(E) -> Self
    where E: Into<Box<dyn error::Error + Send + Sync>> {
        let operation = operation.into();
        move |source| Self::Protocol { operation: operation.clone(), source: source.into() }
    }

    pub(crate) fn exchange<E>(operation: impl Into<Cow<'static, str>>) -> impl Fn(E) -> Self
    where E: Into<Box<dyn error::Error + Send + Sync>> {
        let operation = operation.into();
        move |source| Self::Exchange { operation: operation.clone(), source: source.into() }
    }

    pub(crate) fn refused(subject: impl fmt::Display, reason: &'static str) -> Self { Self::Refused { subject: subject.to_string(), reason } }

    pub(crate) fn unsupported(key: &RecordKey) -> Self { Self::refused(key, "the provider does not support the record set") }

    #[must_use]
    pub const fn rejected(&self) -> bool {
        match self {
            Self::Provider(source) => source.rejected(),
            Self::Protocol { .. } | Self::Refused { .. } => true,
            Self::Exchange { .. } | Self::Stale(_) | Self::Unfinished { .. } | Self::Unconfirmed { .. } | Self::Partial { .. } => false,
        }
    }

    #[must_use]
    pub fn status(&self) -> Option<StatusCode> { self.answered().and_then(ProviderError::status) }

    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Unfinished { progress: Progress::Pending { after }, .. } => *after,
            _ => self.answered().and_then(ProviderError::retry_after),
        }
    }

    #[must_use]
    pub fn is_pending(&self) -> bool {
        match self {
            Self::Unfinished { progress, .. } => matches!(progress, Progress::Pending { .. }),
            Self::Unconfirmed { .. } => true,
            Self::Provider(source) => source.retry_after().is_some(),
            Self::Protocol { .. } | Self::Exchange { .. } | Self::Refused { .. } | Self::Stale(_) | Self::Partial { .. } => false,
        }
    }

    fn answered(&self) -> Option<&ProviderError> {
        match self {
            Self::Provider(source) => Some(source),
            Self::Partial { source, .. } => source.answered(),
            Self::Protocol { .. } | Self::Exchange { .. } | Self::Refused { .. } | Self::Stale(_) | Self::Unfinished { .. } | Self::Unconfirmed { .. } => None,
        }
    }
}
