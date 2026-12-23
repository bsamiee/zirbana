use core::error::Error;
use core::fmt;
use core::num::NonZero;
use std::error::Report;

use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use http::StatusCode;
use itertools::Itertools;
use nonempty_collections::NEVec;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{operation} of `{subject}`")]
pub struct Request {
    pub operation: &'static str,
    pub subject: String,
}

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Independent(NEVec<Self>),
    #[error("{request} failed{}", fmt::from_fn(|out| code.iter().try_for_each(|code| write!(out, " with {code}"))))]
    Rejected { request: Request, status: Option<StatusCode>, code: Option<String>, source: Box<dyn Error + Send + Sync> },
    #[error("{request} has no confirmed outcome")]
    Unconfirmed { request: Request, status: Option<StatusCode>, code: Option<String>, source: Box<dyn Error + Send + Sync> },
    #[error("could not construct {request}")]
    Input { request: Request, source: Box<dyn Error + Send + Sync> },
    #[error("{request} answered no `{field}`")]
    Incomplete { request: Request, field: &'static str },
    #[error("{request} answered unreadable JSON")]
    Decode { request: Request, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("cannot use `{subject}`: {reason}")]
    Configuration { subject: String, reason: &'static str },
    #[error("no store can represent the expiry of bucket `{bucket}` after {days} days")]
    Expiration { bucket: String, days: NonZero<u32> },
    #[error("bucket `{bucket}` has a separate anonymous-access policy")]
    PublicPolicy { bucket: String },
}

impl Request {
    pub(crate) fn new(operation: &'static str, subject: &str) -> Self { Self { operation, subject: subject.to_owned() } }
}

impl StorageError {
    #[must_use]
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Rejected { status, .. } | Self::Unconfirmed { status, .. } => *status,
            Self::Independent(failures) => failures.first().status(),
            _ => None,
        }
    }

    #[must_use]
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Rejected { code, .. } | Self::Unconfirmed { code, .. } => code.as_deref(),
            _ => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn has_code<E: ProvideErrorMetadata>(error: &SdkError<E>, expected: &str) -> bool { error.as_service_error().and_then(ProvideErrorMetadata::code) == Some(expected) }

pub(crate) fn read_error<E>(operation: &'static str, subject: &str) -> impl FnOnce(SdkError<E>) -> StorageError + use<E>
where E: ProvideErrorMetadata + Error + Send + Sync + 'static {
    let request = Request::new(operation, subject);
    move |source| {
        let (status, code) = status_and_code(&source);
        StorageError::Rejected { request, status, code, source: Box::new(source) }
    }
}

pub(crate) fn write_error<E>(operation: &'static str, subject: &str) -> impl FnOnce(SdkError<E>) -> StorageError + use<E>
where E: ProvideErrorMetadata + Error + Send + Sync + 'static {
    let request = Request::new(operation, subject);
    move |source| {
        let (status, code) = status_and_code(&source);
        let is_rejected =
            matches!(source, SdkError::ConstructionFailure(_)) || status.is_some_and(|status| status.is_client_error() && !matches!(status, StatusCode::REQUEST_TIMEOUT | StatusCode::CONFLICT));
        if is_rejected { StorageError::Rejected { request, status, code, source: Box::new(source) } } else { StorageError::Unconfirmed { request, status, code, source: Box::new(source) } }
    }
}

pub(crate) fn input_error<E: Into<Box<dyn Error + Send + Sync>>>(operation: &'static str, subject: &str) -> impl FnOnce(E) -> StorageError + use<E> {
    let request = Request::new(operation, subject);
    move |source| StorageError::Input { request, source: source.into() }
}

fn status_and_code<E: ProvideErrorMetadata>(error: &SdkError<E>) -> (Option<StatusCode>, Option<String>) {
    let code = error.as_service_error().and_then(ProvideErrorMetadata::code);
    let answered = || error.raw_response().and_then(|response| StatusCode::from_u16(response.status().as_u16()).ok());
    let status = match code {
        Some("ExpiredToken" | "ExpiredTokenException") => Some(StatusCode::UNAUTHORIZED),
        Some("InvalidAccessKeyId" | "InvalidClientTokenId") => answered().or(Some(StatusCode::UNAUTHORIZED)),
        Some("AccessDenied" | "SignatureDoesNotMatch") => answered().or(Some(StatusCode::FORBIDDEN)),
        _ => answered(),
    };
    (status, code.map(str::to_owned))
}
