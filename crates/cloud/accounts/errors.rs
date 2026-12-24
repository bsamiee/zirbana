use core::time::Duration;
use core::{error, fmt, iter};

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
    #[error("{provider} cannot use {resource}: {refusal}")]
    Refused { provider: Provider, resource: String, refusal: Refusal },
    #[error("{provider} returned more than one resource for {resource}")]
    Ambiguous { provider: Provider, resource: String },
    #[error("{provider} returned incomplete identity or address data for {resource}")]
    Incomplete { provider: Provider, resource: String },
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
    #[error("{provider} failed to {operation}: {}", causes(source.as_ref()))]
    Sdk { provider: Provider, operation: &'static str, status: Option<StatusCode>, after: Option<Duration>, code: Option<String>, source: Box<dyn error::Error + Send + Sync> },
}

impl ProviderError {
    pub fn sdk<E>(provider: Provider, operation: &'static str) -> impl Fn(E) -> Self
    where E: Into<Box<dyn error::Error + Send + Sync>> {
        move |source| {
            let source = source.into();
            let Answer { status, after, code, .. } = answer(source.as_ref());
            Self::Sdk { provider, operation, status, after, code, source }
        }
    }

    pub fn ambiguous(provider: Provider, resource: impl fmt::Display) -> Self { Self::Ambiguous { provider, resource: resource.to_string() } }

    pub fn incomplete(provider: Provider, resource: impl fmt::Display) -> Self { Self::Incomplete { provider, resource: resource.to_string() } }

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
        let rejected = match &self {
            Self::Unconfirmed(_) | Self::Client(_) | Self::Refused { .. } => true,
            Self::Exchange { source, .. } if source.is_connect() => true,
            Self::Sdk { source, .. } if answer(source.as_ref()).unsent => true,
            _ => self.status().is_some_and(|status| status.is_client_error() && !matches!(status, StatusCode::REQUEST_TIMEOUT | StatusCode::CONFLICT)),
        };
        if rejected { self } else { self.unconfirmed() }
    }

    #[must_use]
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Answered { status, .. } => Some(*status),
            Self::Unconfirmed(source) | Self::Unread { source, .. } => source.status(),
            Self::Sdk { status, .. } => *status,
            _ => None,
        }
    }

    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Answered { after, .. } | Self::Sdk { after, .. } => *after,
            Self::Unconfirmed(source) | Self::Unread { source, .. } => source.retry_after(),
            _ => None,
        }
    }

    #[must_use]
    pub fn refusal(&self) -> Option<Refusal> {
        match self {
            Self::Refused { refusal, .. } => Some(*refusal),
            Self::Unconfirmed(source) | Self::Unread { source, .. } => source.refusal(),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Answer {
    pub status: Option<StatusCode>,
    pub after: Option<Duration>,
    pub code: Option<String>,
    pub unsent: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn answer(source: &(dyn error::Error + 'static)) -> Answer {
    let providers: [fn(&(dyn error::Error + 'static)) -> Option<Answer>; _] = [
        |failure| Some(Answer { unsent: failure.downcast_ref::<reqwest::Error>()?.is_builder(), ..Answer::default() }),
        #[cfg(feature = "azure")]
        crate::azure::answer,
        #[cfg(feature = "google")]
        crate::google::answer,
    ];
    providers.into_iter().find_map(|read| read(source)).unwrap_or_default()
}

fn causes(source: &(dyn error::Error + 'static)) -> impl fmt::Display { fmt::from_fn(move |line| write!(line, "{}", iter::successors(Some(source), |&cause| cause.source()).format(": "))) }
