#[cfg(any(feature = "aws-sdk", feature = "google"))]
use core::any::type_name;
use core::{error::Error, fmt, iter, num::NonZero, time::Duration};
use std::borrow::Cow;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use hyper_util::client::legacy;
use itertools::Itertools;
use reqwest::{Method, StatusCode, Url};
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Display)]
#[display("{provider}'s request {method} {endpoint}")]
pub struct Call {
    pub provider: Provider,
    pub method: Method,
    pub endpoint: Url,
}

impl Call {
    pub fn parameter(&self, name: &str) -> Option<String> { self.endpoint.query_pairs().find_map(|(key, value)| (key == name).then(|| value.into_owned())) }

    pub fn page(&self) -> u64 { self.parameter("page").and_then(|page| page.parse().ok()).unwrap_or(1) }

    pub fn next_page(&self) -> String { self.with("page", &(self.page() + 1).to_string()) }

    pub fn with(&self, name: &str, value: &str) -> String {
        let mut link = self.endpoint.clone();
        link.query_pairs_mut().clear().extend_pairs(self.endpoint.query_pairs().filter(|(key, _)| key != name)).append_pair(name, value);
        link.into()
    }

    pub(crate) fn failed(&self, operation: &'static str, source: impl Into<Box<dyn Error + Send + Sync>>) -> ProviderError {
        ProviderError::about(&self.endpoint)(ProviderError::sdk(self.provider, operation)(source))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, derive_more::From, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Refusal {
    #[display("it does not exist")]
    Absent,
    #[display("it no longer has its recorded identity")]
    Replaced,
    #[display("it has another owner")]
    Foreign,
    #[display("it exists as ordered, and its supplier does not say who ordered it. Confirm its identity and adopt it")]
    Unproven,
    #[from(skip)]
    State(&'static str),
    #[from(skip)]
    Unsupported(&'static str),
    Invalid(&'static str),
}

impl Refusal {
    pub(crate) const UNOWNED: Self = Self::Invalid("changing it needs its recorded owner");

    pub const fn kind(self) -> ErrorKind {
        match self {
            Self::Absent => ErrorKind::NotFound,
            Self::State(_) => ErrorKind::ResourceBusy,
            Self::Unsupported(_) => ErrorKind::Unsupported,
            Self::Replaced | Self::Foreign | Self::Unproven | Self::Invalid(_) => ErrorKind::InvalidInput,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ProviderError {
    #[error(transparent)]
    Unconfirmed(Box<Self>),
    #[error("the request was not sent")]
    NotSent(#[source] io::Error),
    #[error("the request was still in progress at the deadline")]
    TimedOut,
    #[error("{provider} cannot be reached")]
    Unreachable { provider: Provider, source: Arc<Self> },
    #[error("this computer is not signed in to {provider}. {remedy}")]
    SignedOut { provider: Provider, remedy: &'static str, source: Arc<dyn Error + Send + Sync> },
    #[error("{provider} cannot use {resource}: {refusal}")]
    Refused { provider: Provider, resource: String, refusal: Refusal },
    #[error("{provider} returned {defect} for {resource}")]
    Unusable { provider: Provider, defect: &'static str, resource: String },
    #[error("{location} was not read")]
    Unread { location: String, source: Box<Self> },
    #[error("{call} answered {status}{}", fmt::from_fn(|line| if body.is_empty() { Ok(()) } else { write!(line, ": {body}") }))]
    Answered { call: Box<Call>, status: StatusCode, after: Option<Duration>, codes: Vec<u64>, body: String },
    #[error("{provider} failed to {operation}")]
    Sdk { provider: Provider, operation: Cow<'static, str>, answer: Answer, source: Box<dyn Error + Send + Sync> },
}

impl ProviderError {
    pub fn sdk<E>(provider: Provider, operation: &'static str) -> impl Fn(E) -> Self
    where E: Into<Box<dyn Error + Send + Sync>> {
        move |source| {
            let source = source.into();
            Answer::of(source.as_ref()).error(provider, operation, source)
        }
    }

    pub fn shared(failure: &(dyn Error + 'static)) -> Option<Self> {
        causes(failure).find_map(|cause| match cause.downcast_ref().or_else(|| cause.downcast_ref::<Box<Self>>().map(AsRef::as_ref))? {
            Self::Unreachable { provider, source } => Some(Self::Unreachable { provider: *provider, source: Arc::clone(source) }),
            Self::SignedOut { provider, remedy, source } => Some(Self::SignedOut { provider: *provider, remedy, source: Arc::clone(source) }),
            _ => None,
        })
    }

    pub fn incomplete(provider: Provider, resource: impl fmt::Display) -> Self { Self::Unusable { provider, defect: "incomplete identity or address data", resource: resource.to_string() } }

    pub fn unread(location: impl fmt::Display) -> impl Fn(Self) -> Self { move |source| Self::Unread { location: location.to_string(), source: Box::new(source) } }

    pub fn about(subject: impl fmt::Display) -> impl Fn(Self) -> Self {
        let named = move |error| match error {
            Self::Sdk { provider, operation, answer, source } => Self::Sdk { provider, operation: format!("{operation} of {subject}").into(), answer, source },
            error => error,
        };
        move |error| if let Self::Unconfirmed(source) = error { named(*source).unconfirmed() } else { named(error) }
    }

    pub const fn is_rejected(&self) -> bool { !matches!(self, Self::Unconfirmed(_)) }

    pub fn unconfirmed(self) -> Self {
        match self {
            Self::Unconfirmed(_) => self,
            _ => Self::Unconfirmed(Box::new(self)),
        }
    }

    pub fn mutation(self) -> Self {
        let Answer { status, is_unsent, .. } = Answer::of(&self);
        let is_refused = status.is_some_and(|status| matches!(status.as_u16(), 301 | 307 | 308 | 400..=407 | 409..=498 | 501 | 521 | 523 | 525 | 526));
        if is_refused || is_unsent || matches!(self, Self::Unreachable { .. } | Self::Refused { .. }) { self } else { self.unconfirmed() }
    }

    pub fn signed_out(&self) -> Option<Provider> { if let Some(Self::SignedOut { provider, .. }) = Self::shared(self) { Some(provider) } else { None } }

    pub fn kind(&self) -> ErrorKind {
        match self.origin() {
            Self::NotSent(failure) => failure.kind(),
            Self::Refused { refusal, .. } => refusal.kind(),
            Self::TimedOut => ErrorKind::TimedOut,
            Self::Sdk { source, .. } if causes(source.as_ref()).filter_map(<dyn Error>::downcast_ref).any(reqwest::Error::is_timeout) => ErrorKind::TimedOut,
            Self::Unreachable { .. } => ErrorKind::HostUnreachable,
            Self::Answered { call, status: StatusCode::PRECONDITION_FAILED, .. } if call.provider == Provider::Neon => ErrorKind::Unsupported,
            answered => answered.answer().kind(),
        }
    }

    pub fn status(&self) -> Option<StatusCode> { self.answer().status }

    pub fn retry_after(&self) -> Option<Duration> { self.answer().after }

    pub fn codes(&self) -> &[u64] { if let Self::Answered { codes, .. } = self.origin() { codes } else { &[] } }

    pub fn refusal(&self) -> Option<Refusal> { if let Self::Refused { refusal, .. } = self.origin() { Some(*refusal) } else { None } }

    fn answer(&self) -> Answer {
        match self.origin() {
            Self::Answered { status, after, .. } => Answer { status: Some(*status), after: *after, .. },
            Self::Sdk { answer, .. } => *answer,
            Self::NotSent(_) => Answer { is_unsent: true, .. },
            Self::SignedOut { .. } => Answer::unissued(true),
            _ => Answer::default(),
        }
    }

    pub(crate) fn transport(&self) -> Option<&reqwest::Error> { if let Self::Sdk { source, .. } = self { source.downcast_ref() } else { None } }

    fn origin(&self) -> &Self { if let Self::Unconfirmed(source) | Self::Unread { source, .. } = self { source.origin() } else { self } }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Answer {
    pub status: Option<StatusCode> = None,
    pub after: Option<Duration> = None,
    pub is_unsent: bool = false,
    pub remedy: Option<&'static str> = None,
}

impl Answer {
    pub fn kind(self) -> ErrorKind {
        match self.status.as_ref().map(StatusCode::as_u16) {
            None if self.is_unsent => ErrorKind::ConnectionRefused,
            Some(401 | 403) => ErrorKind::PermissionDenied,
            Some(404 | 410) => ErrorKind::NotFound,
            Some(408) => ErrorKind::TimedOut,
            Some(409 | 412 | 423 | 429) => ErrorKind::ResourceBusy,
            Some(400..500) => ErrorKind::InvalidInput,
            None | Some(_) => ErrorKind::Other,
        }
    }

    pub fn error(self, provider: Provider, operation: impl Into<Cow<'static, str>>, source: impl Into<Box<dyn Error + Send + Sync>>) -> ProviderError {
        let source = source.into();
        ProviderError::shared(source.as_ref()).unwrap_or_else(|| match self.remedy {
            Some(remedy) => ProviderError::SignedOut { provider, remedy, source: source.into() },
            None => ProviderError::Sdk { provider, operation: operation.into(), answer: self, source },
        })
    }

    pub fn of(source: &(dyn Error + 'static)) -> Self {
        let readers: [fn(&(dyn Error + 'static)) -> Option<Self>; _] = [
            Self::unconnected,
            Self::told,
            #[cfg(feature = "aws")]
            crate::aws::answer,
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

    fn unconnected(cause: &(dyn Error + 'static)) -> Option<Self> { (is_unconnected(cause) || cause.downcast_ref().is_some_and(reqwest::Error::is_builder)).then_some(Self { is_unsent: true, .. }) }

    fn told(cause: &(dyn Error + 'static)) -> Option<Self> { cause.downcast_ref().map(ProviderError::answer).filter(|told| told.is_unsent || told.status.is_some() || told.after.is_some()) }

    pub(crate) fn unissued(is_refused: bool) -> Self { Self { status: is_refused.then_some(StatusCode::UNAUTHORIZED), is_unsent: true, .. } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Provider {
    pub fn refuse(self, resource: impl fmt::Display, refusal: impl Into<Refusal>) -> ProviderError {
        ProviderError::Refused { provider: self, resource: resource.to_string(), refusal: refusal.into() }
    }

    pub(crate) fn unchangeable(self, id: &str) -> ProviderError { self.refuse(id, Refusal::Unsupported("the provider has no change for it")) }

    pub(crate) fn uncreatable(self, owner: Uuid) -> ProviderError { self.refuse(format_args!("the resource of {owner}"), Refusal::Unsupported("the provider makes it with what holds it")) }

    pub(crate) fn unmarkable(self, id: &str) -> ProviderError { self.refuse(id, Refusal::Unsupported("the provider records no owner on it")) }

    pub fn decode<'wire, T>(self, value: impl Deserializer<'wire, Error = serde_json::Error>) -> Result<T, ProviderError>
    where T: Deserialize<'wire> {
        serde_path_to_error::deserialize(value).map_err(ProviderError::sdk(self, "decode the resource"))
    }

    pub fn gibibytes<Count>(self, bytes: NonZero<u64>) -> Result<Count, ProviderError>
    where Count: TryFrom<u64, Error: Into<Box<dyn Error + Send + Sync>>> {
        bytes.get().div_ceil(1 << 30).try_into().map_err(ProviderError::sdk(self, "represent the size in GiB"))
    }

    pub(crate) fn sole<T: fmt::Display>(self, reachable: &str, listed: Vec<T>, is_selected: impl Fn(&T) -> bool) -> Result<T, ProviderError> {
        let names = listed.iter().format(", ").to_string();
        let selected = listed.into_iter().filter(is_selected).exactly_one();
        selected.map_err(|_| self.refuse(format_args!("{reachable} [{names}]"), "the request needs one of them. State its ID"))
    }

    pub fn unique<T>(self, resource: impl fmt::Display, found: impl IntoIterator<Item = T>) -> Result<Option<T>, ProviderError> {
        found.into_iter().at_most_one().map_err(|_| ProviderError::Unusable { provider: self, defect: "more than one resource", resource: resource.to_string() })
    }
}

#[cfg(any(feature = "aws-sdk", feature = "google"))]
pub(crate) fn completion<T>(suffix: &str) -> String { format!("complete {}", type_name::<T>().rsplit("::").next().unwrap_or_default().trim_end_matches(suffix)) }

pub fn present<T>(answer: Result<T, ProviderError>) -> Result<Option<T>, ProviderError> {
    match answer {
        Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(None),
        found => found.map(Some),
    }
}

pub(crate) fn is_unconnected(cause: &(dyn Error + 'static)) -> bool { cause.downcast_ref().is_some_and(legacy::Error::is_connect) }

pub(crate) fn causes<'chain>(source: &'chain (dyn Error + 'static)) -> impl Iterator<Item = &'chain (dyn Error + 'static)> { iter::successors(Some(source), |&cause| cause.source()) }
