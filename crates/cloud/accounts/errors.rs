use core::time::Duration;
use core::{error, fmt, iter};

use hyper_util::client::legacy;
use itertools::Itertools;
use reqwest::{StatusCode, Url};
use serde::Serialize;

use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Display)]
#[display("{provider}'s request to {endpoint}")]
pub struct Call {
    pub provider: Provider,
    pub endpoint: Box<Url>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, derive_more::From)]
#[serde(rename_all = "kebab-case")]
pub enum Refusal {
    #[display("it does not exist")]
    Absent,
    #[display("it no longer has its recorded identity")]
    Replaced,
    #[display("it has another owner")]
    Foreign,
    #[from(skip)]
    State(&'static str),
    #[from(skip)]
    Unsupported(&'static str),
    Invalid(&'static str),
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error(transparent)]
    Unconfirmed(Box<Self>),
    #[error("no credential was issued: {0}")]
    Unissued(#[source] Box<Self>),
    #[error("{provider} cannot use {resource}: {refusal}")]
    Refused { provider: Provider, resource: String, refusal: Refusal },
    #[error("{provider} returned {defect} for {resource}")]
    Unusable { provider: Provider, defect: &'static str, resource: String },
    #[error("{location} was not read: {source}")]
    Unread { location: String, source: Box<Self> },
    #[error("no HTTPS client starts on this host")]
    Client(#[source] reqwest::Error),
    #[error("{call} got no whole answer: {source}")]
    Exchange { call: Call, source: reqwest::Error },
    #[error("{call} answered {status}{}", fmt::from_fn(|line| if body.is_empty() { Ok(()) } else { write!(line, ": {body}") }))]
    Answered { call: Call, status: StatusCode, after: Option<Duration>, body: String },
    #[error("{call} answered unreadable JSON: {source}")]
    Undecoded { call: Call, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{provider} failed to {operation}: {}", causes(source.as_ref()).format(": "))]
    Sdk { provider: Provider, operation: &'static str, status: Option<StatusCode>, after: Option<Duration>, source: Box<dyn error::Error + Send + Sync> },
}

impl ProviderError {
    pub fn sdk<E>(provider: Provider, operation: &'static str) -> impl Fn(E) -> Self
    where E: Into<Box<dyn error::Error + Send + Sync>> {
        move |source| {
            let source = source.into();
            let Answer { status, after, .. } = Answer::of(source.as_ref());
            Self::Sdk { provider, operation, status, after, source }
        }
    }

    pub fn ambiguous(provider: Provider, resource: impl fmt::Display) -> Self { Self::Unusable { provider, defect: "more than one resource", resource: resource.to_string() } }

    pub fn incomplete(provider: Provider, resource: impl fmt::Display) -> Self { Self::Unusable { provider, defect: "incomplete identity or address data", resource: resource.to_string() } }

    pub fn unread(location: impl fmt::Display) -> impl Fn(Self) -> Self { move |source| Self::Unread { location: location.to_string(), source: Box::new(source) } }

    #[must_use]
    pub const fn rejected(&self) -> bool { !matches!(self, Self::Unconfirmed(_)) }

    #[must_use]
    pub fn unconfirmed(self) -> Self {
        match self {
            Self::Unconfirmed(_) => self,
            _ => Self::Unconfirmed(Box::new(self)),
        }
    }

    #[must_use]
    pub fn mutation(self) -> Self {
        let is_rejected = match &self {
            Self::Unconfirmed(_) | Self::Unissued(_) | Self::Client(_) | Self::Refused { .. } => true,
            Self::Exchange { source, .. } if Answer::of(source).is_unsent => true,
            Self::Sdk { source, .. } if Answer::of(source.as_ref()).is_unsent => true,
            _ => self.status().is_some_and(|status| match status.as_u16() {
                408 | 499 => false,
                301 | 307 | 308 | 400..=499 | 501 | 521 | 523 | 525 | 526 => true,
                _ => false,
            }),
        };
        if is_rejected { self } else { self.unconfirmed() }
    }

    #[must_use]
    pub fn status(&self) -> Option<StatusCode> {
        match self.origin() {
            Self::Answered { status, .. } => Some(*status),
            Self::Unissued(source) => source.status().filter(|status| matches!(status.as_u16(), 400 | 401 | 403)).map(|_| StatusCode::UNAUTHORIZED),
            Self::Sdk { status, .. } => *status,
            _ => None,
        }
    }

    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> { if let Self::Answered { after, .. } | Self::Sdk { after, .. } = self.origin() { *after } else { None } }

    #[must_use]
    pub fn refusal(&self) -> Option<Refusal> { if let Self::Refused { refusal, .. } = self.origin() { Some(*refusal) } else { None } }

    fn origin(&self) -> &Self { if let Self::Unconfirmed(source) | Self::Unread { source, .. } = self { source.origin() } else { self } }
}

#[derive(Debug, Default)]
pub(crate) struct Answer {
    pub status: Option<StatusCode>,
    pub after: Option<Duration>,
    pub is_unsent: bool,
}

impl Answer {
    pub(crate) fn of(source: &(dyn error::Error + 'static)) -> Self {
        let readers: [fn(&(dyn error::Error + 'static)) -> Option<Self>; _] = [
            Self::unconnected,
            #[cfg(feature = "aws-sdk")]
            crate::aws_sdk::answer,
            #[cfg(feature = "azure")]
            crate::azure::answer,
            #[cfg(feature = "google")]
            crate::google::answer,
        ];
        causes(source).find_map(|cause| readers.iter().find_map(|read| read(cause))).unwrap_or_default()
    }

    fn unconnected(cause: &(dyn error::Error + 'static)) -> Option<Self> {
        let is_unsent = cause.downcast_ref().is_some_and(reqwest::Error::is_builder) || cause.downcast_ref().is_some_and(legacy::Error::is_connect);
        is_unsent.then(|| Self { is_unsent, ..Self::default() })
    }

    #[cfg(any(feature = "aws-sdk", feature = "azure", feature = "google"))]
    pub(crate) fn unissued(is_refused: bool) -> Self { Self { status: is_refused.then_some(StatusCode::UNAUTHORIZED), after: None, is_unsent: true } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn present<T>(answer: Result<T, ProviderError>) -> Result<Option<T>, ProviderError> {
    match answer {
        Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(None),
        found => found.map(Some),
    }
}

pub(crate) fn causes<'chain>(source: &'chain (dyn error::Error + 'static)) -> impl Iterator<Item = &'chain (dyn error::Error + 'static)> { iter::successors(Some(source), |cause| cause.source()) }
