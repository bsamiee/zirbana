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

// --- [FAILURES]

#[derive(Debug, Clone, derive_more::Display)]
#[display("{provider}'s request {method} {endpoint}")]
pub struct Call {
    pub provider: Provider,
    pub method: Method,
    pub endpoint: Url,
}

impl Call {
    pub fn parameter(&self, name: &str) -> Option<String> { self.endpoint.query_pairs().find_map(|(key, value)| (key == name).then(|| value.into_owned())) }

    pub fn next_page(&self, last: u64) -> Option<String> {
        let page = self.parameter("page").and_then(|page| page.parse().ok()).unwrap_or(1);
        (page < last).then(|| self.with("page", &(page + 1).to_string()))
    }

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

    pub fn kind(self) -> ErrorKind { Status::from(self).kind() }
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
    Answered { call: Box<Call>, status: StatusCode, answer: Answer, codes: Vec<u64>, body: String },
    #[error("{provider} failed to {operation}")]
    Sdk { provider: Provider, operation: Cow<'static, str>, answer: Answer, source: Box<dyn Error + Send + Sync> },
}

impl ProviderError {
    pub fn sdk<E>(provider: Provider, operation: impl Into<Cow<'static, str>>) -> impl Fn(E) -> Self
    where E: Into<Box<dyn Error + Send + Sync>> {
        let operation = operation.into();
        move |source| {
            let source = source.into();
            Answer::of(source.as_ref()).error(provider, operation.clone(), source)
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
    pub fn is_final(&self) -> bool { self.is_rejected() && self.status().is_final() }
    pub fn signed_out(&self) -> Option<Provider> { if let Some(Self::SignedOut { provider, .. }) = Self::shared(self) { Some(provider) } else { None } }
    pub fn kind(&self) -> ErrorKind { if let Self::NotSent(failure) = self.origin() { failure.kind() } else { self.status().kind() } }
    pub fn status(&self) -> Status { self.answer().status }
    pub fn retry_after(&self) -> Option<Duration> { self.answer().after }
    pub fn codes(&self) -> &[u64] { if let Self::Answered { codes, .. } = self.origin() { codes } else { &[] } }
    pub fn refusal(&self) -> Option<Refusal> { if let Self::Refused { refusal, .. } = self.origin() { Some(*refusal) } else { None } }

    pub fn unconfirmed(self) -> Self {
        match self {
            Self::Unconfirmed(_) => self,
            _ => Self::Unconfirmed(Box::new(self)),
        }
    }

    pub fn mutation(self) -> Self { if self.status().is_open() { self.unconfirmed() } else { self } }

    pub(crate) fn transport(&self) -> Option<&reqwest::Error> { if let Self::Sdk { source, .. } = self { source.downcast_ref() } else { None } }

    fn answer(&self) -> Answer {
        match self {
            Self::Unconfirmed(source) | Self::Unread { source, .. } => source.answer(),
            Self::Answered { answer, .. } | Self::Sdk { answer, .. } => *answer,
            Self::Refused { refusal, .. } => Status::from(*refusal).into(),
            Self::NotSent(_) => Status::Invalid.into(),
            Self::SignedOut { .. } => Status::Unauthenticated.into(),
            Self::TimedOut => Status::TimedOut.into(),
            Self::Unreachable { .. } => Status::Unsent.into(),
            Self::Unusable { .. } => Status::Unreadable.into(),
        }
    }

    fn origin(&self) -> &Self { if let Self::Unconfirmed(source) | Self::Unread { source, .. } = self { source.origin() } else { self } }
}

// --- [ANSWERS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Status {
    Unsent,
    Unauthenticated,
    Forbidden,
    Absent,
    Conflict,
    Changed,
    Locked,
    Throttled,
    Exhausted,
    Unsupported,
    Invalid,
    Unreadable,
    TimedOut,
    #[default]
    Unknown,
}

impl Status {
    pub const fn kind(self) -> ErrorKind {
        match self {
            Self::Unsent => ErrorKind::HostUnreachable,
            Self::Unauthenticated | Self::Forbidden => ErrorKind::PermissionDenied,
            Self::Absent => ErrorKind::NotFound,
            Self::Conflict | Self::Changed | Self::Locked | Self::Throttled => ErrorKind::ResourceBusy,
            Self::Unsupported => ErrorKind::Unsupported,
            Self::Invalid => ErrorKind::InvalidInput,
            Self::TimedOut => ErrorKind::TimedOut,
            Self::Exhausted | Self::Unreadable | Self::Unknown => ErrorKind::Other,
        }
    }

    pub const fn is_open(self) -> bool { matches!(self, Self::Unreadable | Self::TimedOut | Self::Unknown) }
    pub const fn is_final(self) -> bool { matches!(self, Self::Unauthenticated | Self::Forbidden | Self::Absent | Self::Unsupported | Self::Invalid) }
}

impl From<StatusCode> for Status {
    fn from(code: StatusCode) -> Self {
        match code.as_u16() {
            401 | 407 => Self::Unauthenticated,
            403 => Self::Forbidden,
            404 | 410 => Self::Absent,
            405 | 501 => Self::Unsupported,
            408 => Self::TimedOut,
            409 => Self::Conflict,
            412 => Self::Changed,
            423 => Self::Locked,
            429 => Self::Throttled,
            521 | 523 | 525 | 526 => Self::Unsent,
            301 | 307 | 308 | 400..=498 => Self::Invalid,
            _ => Self::Unknown,
        }
    }
}

impl From<Refusal> for Status {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Absent => Self::Absent,
            Refusal::State(_) => Self::Conflict,
            Refusal::Unsupported(_) => Self::Unsupported,
            Refusal::Replaced | Refusal::Foreign | Refusal::Unproven | Refusal::Invalid(_) => Self::Invalid,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Answer {
    pub status: Status = Status::Unknown,
    pub after: Option<Duration> = None,
    pub remedy: Option<&'static str> = None,
}

impl Answer {
    pub fn of(source: &(dyn Error + 'static)) -> Self {
        let readers: [fn(&(dyn Error + 'static)) -> Option<Self>; _] = [
            Self::exchanged,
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

    pub fn error(self, provider: Provider, operation: impl Into<Cow<'static, str>>, source: impl Into<Box<dyn Error + Send + Sync>>) -> ProviderError {
        let source = source.into();
        ProviderError::shared(source.as_ref()).unwrap_or_else(|| match self.remedy {
            Some(remedy) => ProviderError::SignedOut { provider, remedy, source: source.into() },
            None => ProviderError::Sdk { provider, operation: operation.into(), answer: self, source },
        })
    }

    fn exchanged(cause: &(dyn Error + 'static)) -> Option<Self> {
        let status = match cause.downcast_ref::<reqwest::Error>() {
            Some(request) if request.is_builder() => Status::Invalid,
            Some(request) if request.is_connect() => Status::Unsent,
            Some(request) if request.is_timeout() => Status::TimedOut,
            None if is_unconnected(cause) => Status::Unsent,
            None if cause.is::<serde_path_to_error::Error<serde_json::Error>>() => Status::Unreadable,
            Some(_) | None => return None,
        };
        Some(status.into())
    }

    fn told(cause: &(dyn Error + 'static)) -> Option<Self> { cause.downcast_ref().map(ProviderError::answer).filter(|told| told.status != Status::Unknown || told.after.is_some()) }
}

impl From<Status> for Answer {
    fn from(status: Status) -> Self { Self { status, .. } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Provider {
    pub fn refuse(self, resource: impl fmt::Display, refusal: impl Into<Refusal>) -> ProviderError {
        ProviderError::Refused { provider: self, resource: resource.to_string(), refusal: refusal.into() }
    }

    pub fn decode<'wire, T>(self, value: impl Deserializer<'wire, Error = serde_json::Error>) -> Result<T, ProviderError>
    where T: Deserialize<'wire> {
        serde_path_to_error::deserialize(value).map_err(ProviderError::sdk(self, "decode the resource"))
    }

    pub fn gibibytes<Count>(self, bytes: NonZero<u64>) -> Result<Count, ProviderError>
    where Count: TryFrom<u64, Error: Into<Box<dyn Error + Send + Sync>>> {
        bytes.get().div_ceil(1 << 30).try_into().map_err(ProviderError::sdk(self, "represent the size in GiB"))
    }

    pub fn unique<T>(self, resource: impl fmt::Display, found: impl IntoIterator<Item = T>) -> Result<Option<T>, ProviderError> {
        found.into_iter().at_most_one().map_err(|_| ProviderError::Unusable { provider: self, defect: "more than one resource", resource: resource.to_string() })
    }

    pub(crate) fn unchangeable(self, id: &str) -> ProviderError { self.refuse(id, Refusal::Unsupported("the provider has no change for it")) }
    pub(crate) fn uncreatable(self, owner: Uuid) -> ProviderError { self.refuse(format_args!("the resource of {owner}"), Refusal::Unsupported("the provider makes it with what holds it")) }
    pub(crate) fn unmarkable(self, id: &str) -> ProviderError { self.refuse(id, Refusal::Unsupported("the provider records no owner on it")) }

    pub(crate) fn sole<T: fmt::Display>(self, reachable: &str, listed: Vec<T>, is_selected: impl Fn(&T) -> bool) -> Result<T, ProviderError> {
        let names = listed.iter().format(", ").to_string();
        let selected = listed.into_iter().filter(is_selected).exactly_one();
        selected.map_err(|_| self.refuse(format_args!("{reachable} [{names}]"), "the request needs one of them. State its ID"))
    }
}

pub fn present<T>(answer: Result<T, ProviderError>) -> Result<Option<T>, ProviderError> {
    match answer {
        Err(error) if error.status() == Status::Absent => Ok(None),
        found => found.map(Some),
    }
}

#[cfg(any(feature = "aws-sdk", feature = "google"))]
pub(crate) fn completion<T>(suffix: &str) -> String { format!("complete {}", type_name::<T>().rsplit("::").next().unwrap_or_default().trim_end_matches(suffix)) }

pub(crate) fn is_unconnected(cause: &(dyn Error + 'static)) -> bool { cause.downcast_ref().is_some_and(legacy::Error::is_connect) }
pub(crate) fn causes<'chain>(source: &'chain (dyn Error + 'static)) -> impl Iterator<Item = &'chain (dyn Error + 'static)> { iter::successors(Some(source), |&cause| cause.source()) }
