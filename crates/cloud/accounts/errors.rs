use core::time::Duration;
use core::{error, fmt, iter};
use std::sync::Arc;

use hyper_util::client::legacy;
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
#[non_exhaustive]
pub enum ProviderError {
    #[error(transparent)]
    Unconfirmed(Box<Self>),
    #[error("no credential was issued")]
    Unissued(#[source] Box<Self>),
    #[error("{provider} cannot be reached")]
    Unreachable { provider: Provider, source: Arc<Self> },
    #[error("{provider} cannot use {resource}: {refusal}")]
    Refused { provider: Provider, resource: String, refusal: Refusal },
    #[error("{provider} returned {defect} for {resource}")]
    Unusable { provider: Provider, defect: &'static str, resource: String },
    #[error("{location} was not read")]
    Unread { location: String, source: Box<Self> },
    #[error("no HTTPS client starts on this host")]
    Client(#[source] reqwest::Error),
    #[error("{call} got no whole answer")]
    Exchange { call: Call, source: reqwest::Error },
    #[error("{call} answered {status}{}", fmt::from_fn(|line| if body.is_empty() { Ok(()) } else { write!(line, ": {body}") }))]
    Answered { call: Call, status: StatusCode, after: Option<Duration>, body: String },
    #[error("{call} answered unreadable JSON")]
    Undecoded { call: Call, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{provider} failed to {operation}")]
    Sdk { provider: Provider, operation: &'static str, status: Option<StatusCode>, after: Option<Duration>, source: Box<dyn error::Error + Send + Sync> },
}

impl ProviderError {
    pub fn sdk<E>(provider: Provider, operation: &'static str) -> impl Fn(E) -> Self
    where E: Into<Box<dyn error::Error + Send + Sync>> {
        move |source| {
            let source = source.into();
            let Answer { status, after, .. } = Answer::of(source.as_ref());
            Self::unreachable(source.as_ref()).unwrap_or(Self::Sdk { provider, operation, status, after, source })
        }
    }

    #[must_use]
    pub fn unreachable(failure: &(dyn error::Error + 'static)) -> Option<Self> {
        causes(failure).find_map(|cause| match cause.downcast_ref().or_else(|| cause.downcast_ref::<Box<Self>>().map(AsRef::as_ref))? {
            Self::Unreachable { provider, source } => Some(Self::Unreachable { provider: *provider, source: Arc::clone(source) }),
            _ => None,
        })
    }

    pub fn ambiguous(provider: Provider, resource: impl fmt::Display) -> Self { Self::Unusable { provider, defect: "more than one resource", resource: resource.to_string() } }

    pub fn incomplete(provider: Provider, resource: impl fmt::Display) -> Self { Self::Unusable { provider, defect: "incomplete identity or address data", resource: resource.to_string() } }

    pub fn unread(location: impl fmt::Display) -> impl Fn(Self) -> Self { move |source| Self::Unread { location: location.to_string(), source: Box::new(source) } }

    #[must_use]
    pub const fn is_rejected(&self) -> bool { !matches!(self, Self::Unconfirmed(_)) }

    #[must_use]
    pub fn unconfirmed(self) -> Self {
        match self {
            Self::Unconfirmed(_) => self,
            _ => Self::Unconfirmed(Box::new(self)),
        }
    }

    #[must_use]
    pub fn mutation(self) -> Self {
        let is_refused = self.status().is_some_and(|status| matches!(status.as_u16(), 301 | 307 | 308 | 400..=407 | 409..=498 | 501 | 521 | 523 | 525 | 526));
        let is_rejected = is_refused || Answer::of(&self).is_unsent || matches!(self, Self::Unconfirmed(_) | Self::Unissued(_) | Self::Unreachable { .. } | Self::Refused { .. });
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
            Self::told,
            #[cfg(feature = "aws-sdk")]
            crate::aws_sdk::answer,
            #[cfg(feature = "azure")]
            crate::azure::answer,
            #[cfg(feature = "google")]
            crate::google::answer,
            #[cfg(feature = "object-store")]
            crate::object_store::answer,
        ];
        causes(source).find_map(|cause| readers.iter().find_map(|read| read(cause))).unwrap_or_default()
    }

    fn unconnected(cause: &(dyn error::Error + 'static)) -> Option<Self> {
        let is_unsent = cause.downcast_ref().is_some_and(reqwest::Error::is_builder) || is_unconnected(cause);
        is_unsent.then(|| Self { is_unsent, ..Self::default() })
    }

    fn told(cause: &(dyn error::Error + 'static)) -> Option<Self> {
        let error = cause.downcast_ref::<ProviderError>()?;
        let is_unsent = matches!(error.origin(), ProviderError::Unissued(_));
        (is_unsent || error.status().is_some()).then(|| Self { status: error.status(), after: error.retry_after(), is_unsent })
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

pub(crate) fn is_unconnected(cause: &(dyn error::Error + 'static)) -> bool { cause.downcast_ref().is_some_and(legacy::Error::is_connect) }

pub(crate) fn causes<'chain>(source: &'chain (dyn error::Error + 'static)) -> impl Iterator<Item = &'chain (dyn error::Error + 'static)> { iter::successors(Some(source), |cause| cause.source()) }
