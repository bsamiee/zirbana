use core::{error, fmt, iter};

use itertools::Itertools;
use reqwest::{StatusCode, Url};

use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Display)]
#[display("{provider}'s request to {endpoint}")]
pub struct Call {
    pub provider: Provider,
    pub endpoint: Box<Url>,
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error(transparent)]
    Unconfirmed(Box<Self>),
    #[error("{provider} cannot use {resource}: {reason}")]
    Configuration { provider: Provider, resource: String, reason: &'static str },
    #[error("{provider} returned more than one resource for {resource}")]
    Ambiguous { provider: Provider, resource: String },
    #[error("{provider} returned incomplete identity or address data for {resource}")]
    Incomplete { provider: Provider, resource: String },
    #[error("no HTTPS client starts on this host")]
    Client(#[source] reqwest::Error),
    #[error("the request to {provider} could not be built: {source}")]
    Request { provider: Provider, source: reqwest::Error },
    #[error("{call} got no whole answer: {source}")]
    Exchange { call: Call, source: reqwest::Error },
    #[error("{call} answered {status}{}", fmt::from_fn(|line| if body.is_empty() { Ok(()) } else { write!(line, ": {body}") }))]
    Answered { call: Call, status: StatusCode, body: String },
    #[error("{call} answered unreadable JSON: {source}")]
    Undecoded { call: Call, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{provider} returned an invalid pagination link for {endpoint}")]
    Pagination { provider: Provider, endpoint: Url },
    #[error("{provider} failed to {operation}: {}", causes(source.as_ref()))]
    Sdk { provider: Provider, operation: &'static str, status: Option<StatusCode>, code: Option<String>, source: Box<dyn error::Error + Send + Sync> },
}

impl ProviderError {
    pub fn sdk<E>(provider: Provider, operation: &'static str) -> impl Fn(E) -> Self
    where E: Into<Box<dyn error::Error + Send + Sync>> {
        move |source| {
            let source = source.into();
            let Answer { status, code, .. } = answer(source.as_ref());
            Self::Sdk { provider, operation, status, code, source }
        }
    }

    pub fn configuration(provider: Provider, resource: impl fmt::Display, reason: &'static str) -> Self { Self::Configuration { provider, resource: resource.to_string(), reason } }

    pub fn ambiguous(provider: Provider, resource: impl fmt::Display) -> Self { Self::Ambiguous { provider, resource: resource.to_string() } }

    pub fn incomplete(provider: Provider, resource: impl fmt::Display) -> Self { Self::Incomplete { provider, resource: resource.to_string() } }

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
            Self::Unconfirmed(_) | Self::Client(_) | Self::Request { .. } | Self::Configuration { .. } => true,
            Self::Sdk { source, .. } if answer(source.as_ref()).unsent => true,
            _ => self.status().is_some_and(|status| status.is_client_error() && !matches!(status, StatusCode::REQUEST_TIMEOUT | StatusCode::CONFLICT)),
        };
        if rejected { self } else { self.unconfirmed() }
    }

    #[must_use]
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Answered { status, .. } => Some(*status),
            Self::Unconfirmed(source) => source.status(),
            Self::Sdk { status, .. } => *status,
            _ => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Answer {
    pub status: Option<StatusCode>,
    pub code: Option<String>,
    pub unsent: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn answer(source: &(dyn error::Error + 'static)) -> Answer {
    let providers: [fn(&(dyn error::Error + 'static)) -> Option<Answer>; _] = [
        #[cfg(feature = "azure")]
        crate::azure::answer,
        #[cfg(feature = "google")]
        crate::google::answer,
    ];
    providers.into_iter().find_map(|read| read(source)).unwrap_or_default()
}

fn causes(source: &(dyn error::Error + 'static)) -> impl fmt::Display { fmt::from_fn(move |line| write!(line, "{}", iter::successors(Some(source), |&cause| cause.source()).format(": "))) }
