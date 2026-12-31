use core::{error, fmt, time::Duration};
use std::{collections::BTreeSet, io::ErrorKind};

use hickory_resolver::proto::rr::RecordType;
use itertools::Itertools;
use jiff::Timestamp;
use zirbana_accounts::{ProviderError, Status};

use crate::capabilities::Unsupported;
use crate::records::RecordKey;
use crate::{delegation::Delegation, moves::Copies, propagation::Propagation, zones::Content};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DnsError {
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error("could not {operation}: {source}")]
    Protocol { operation: String, source: Box<dyn error::Error + Send + Sync> },
    #[error("{subject} is refused: {reason}")]
    Refused { subject: String, reason: &'static str },
    #[error("{key} is refused: {reason}")]
    Unsupported { key: RecordKey, reason: Unsupported, source: Option<Box<ProviderError>> },
    #[error("the name servers of {zone} do not answer as published yet{}", fmt::from_fn(|lines| unproven.iter().try_for_each(|proof| write!(lines, "\n{proof}"))))]
    Unconfirmed { zone: String, unproven: Vec<Propagation>, source: Option<Box<Self>> },
    #[error("the provider made a part of the changes ({}), and another one failed: {source}", completed.iter().format(", "))]
    Partial { completed: Vec<RecordKey>, source: Box<Self> },
    #[error("{key} differs between both copies. The source holds {}, the destination {}. Give both the same", content(copies.source.as_ref()), content(copies.destination.as_ref()))]
    Diverged { key: RecordKey, copies: Box<Copies<Option<Content>>> },
    #[error("{zone} cannot move to its other provider as it is:{}", fmt::from_fn(|lines| reasons.iter().try_for_each(|reason| write!(lines, "\n{reason}"))))]
    Unmovable { zone: String, reasons: Vec<Self> },
    #[error("every server of the parent zone has to name {} and no others:\n{delegation}", servers.iter().format(", "))]
    Undelegated { servers: BTreeSet<String>, delegation: Box<Delegation> },
    #[error("resolvers can hold the former {kind} records of {zone} until {until}")]
    Held { zone: String, kind: RecordType, until: Timestamp },
    #[error("the source of the move of {zone} no longer exists, and whoever is still sent there can get no answer: {source}")]
    Missing { zone: String, source: Box<Self> },
}

impl DnsError {
    pub(crate) fn protocol<E>(operation: impl fmt::Display) -> impl Fn(E) -> Self
    where E: Into<Box<dyn error::Error + Send + Sync>> {
        move |source| Self::Protocol { operation: operation.to_string(), source: source.into() }
    }

    pub(crate) fn refused(subject: impl fmt::Display, reason: &'static str) -> Self { Self::Refused { subject: subject.to_string(), reason } }

    pub(crate) fn unsupported(key: &RecordKey) -> impl Fn(Unsupported) -> Self { move |reason| Self::Unsupported { key: key.clone(), reason, source: None } }

    pub const fn is_rejected(&self) -> bool {
        match self {
            Self::Provider(source) => source.is_rejected(),
            Self::Protocol { .. } | Self::Refused { .. } | Self::Unsupported { .. } | Self::Diverged { .. } | Self::Unmovable { .. } => true,
            Self::Unconfirmed { .. } | Self::Partial { .. } | Self::Undelegated { .. } | Self::Held { .. } | Self::Missing { .. } => false,
        }
    }

    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Provider(source) => source.kind(),
            Self::Partial { source, .. } | Self::Missing { source, .. } => source.kind(),
            Self::Protocol { .. } => ErrorKind::Other,
            Self::Unmovable { reasons, .. } if reasons.iter().all(|reason| matches!(reason.kind(), ErrorKind::ResourceBusy | ErrorKind::TimedOut)) => ErrorKind::TimedOut,
            Self::Refused { .. } | Self::Unsupported { .. } | Self::Diverged { .. } | Self::Unmovable { .. } => ErrorKind::InvalidInput,
            Self::Unconfirmed { .. } | Self::Undelegated { .. } | Self::Held { .. } => ErrorKind::TimedOut,
        }
    }

    pub fn status(&self) -> Option<Status> { self.provider_error().map(ProviderError::status) }

    pub fn retry_after(&self) -> Option<Duration> { self.provider_error()?.retry_after() }

    fn provider_error(&self) -> Option<&ProviderError> {
        match self {
            Self::Provider(source) => Some(source),
            Self::Partial { source, .. } | Self::Missing { source, .. } | Self::Unconfirmed { source: Some(source), .. } => source.provider_error(),
            Self::Unsupported { source, .. } => source.as_deref(),
            Self::Protocol { .. } | Self::Refused { .. } | Self::Unconfirmed { source: None, .. } | Self::Diverged { .. } | Self::Unmovable { .. } | Self::Undelegated { .. } | Self::Held { .. } =>
                None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn content(held: Option<&Content>) -> impl fmt::Display {
    fmt::from_fn(move |text| match held {
        Some(content) => write!(text, "{content}"),
        None => text.write_str("nothing"),
    })
}
