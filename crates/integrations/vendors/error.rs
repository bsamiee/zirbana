use core::{error, fmt, iter};

use itertools::Itertools;
use reqwest::{StatusCode, Url};
use sysexits::ExitCode;
use zirbana_document::names::Name;
use zirbana_document::secret::Secret;

use crate::account::Provider;

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Exchange {
    #[display("could not be built")]
    Token,
    #[display("got no whole answer")]
    Answer,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Display)]
pub enum Call {
    #[display("{provider}'s request to {endpoint}")]
    Request { provider: Provider, endpoint: Box<Url> },
    #[display("Cloudflare's `GET {path}`")]
    Cloudflare { path: String },
    #[display("Doppler's read of the config `{config}` of its project `{project}`")]
    Doppler { project: Name, config: Name },
}

impl Call {
    pub(crate) fn request(provider: Provider, endpoint: &Url) -> Self { Self::Request { provider, endpoint: Box::new(endpoint.clone()) } }
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum VendorsError {
    #[error("no HTTPS client starts on this host")]
    Client(#[source] reqwest::Error),
    #[error("{call} {failed}: {source}")]
    Exchange { call: Call, failed: Exchange, source: reqwest::Error },
    #[error("{call} answered {status}{}", fmt::from_fn(|line| if body.is_empty() { Ok(()) } else { write!(line, ": {body}") }))]
    Answered { call: Call, status: StatusCode, body: String },
    #[error("{call} answered JSON this engine cannot read: {source}")]
    Undecoded { call: Call, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{target} needs {credential}")]
    MissingCredential { target: String, credential: Secret },
    #[error("{target} cannot supply the requested instance. {reason}")]
    Capacity { target: String, reason: String },
    #[error("{provider} did not list {sku} in {location}")]
    MissingOffering { provider: Provider, sku: String, location: String },
    #[error("{provider} did not find instance {id}")]
    MissingInstance { provider: Provider, id: String },
    #[error("{provider} returned an invalid pagination link for {endpoint}")]
    Pagination { provider: Provider, endpoint: Url },
    #[error("{provider} failed to {operation}: {}", causes(source.as_ref()))]
    Sdk { provider: Provider, operation: &'static str, source: Box<dyn error::Error + Send + Sync> },
}

impl From<&VendorsError> for ExitCode {
    fn from(value: &VendorsError) -> Self {
        match value {
            VendorsError::Client(_) => Self::Software,
            VendorsError::Exchange { failed: Exchange::Token, .. } | VendorsError::Capacity { .. } | VendorsError::MissingCredential { .. } => Self::Config,
            VendorsError::Answered { status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, .. } => Self::NoPerm,
            VendorsError::Sdk { source, .. }
                if source
                    .downcast_ref::<azure_core::Error>()
                    .and_then(azure_core::Error::http_status)
                    .is_some_and(|status| matches!(status, azure_core::http::StatusCode::Unauthorized | azure_core::http::StatusCode::Forbidden)) =>
                Self::NoPerm,
            VendorsError::Sdk { source, .. }
                if source
                    .downcast_ref::<google_cloud_gax::error::Error>()
                    .and_then(google_cloud_gax::error::Error::http_status_code)
                    .and_then(|status| StatusCode::from_u16(status).ok())
                    .is_some_and(|status| matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) =>
                Self::NoPerm,
            VendorsError::Answered { call: Call::Doppler { .. }, status: StatusCode::NOT_FOUND, .. } | VendorsError::MissingOffering { .. } | VendorsError::MissingInstance { .. } => Self::DataErr,
            VendorsError::Exchange { call: _, failed: Exchange::Answer, source: _ } | VendorsError::Answered { .. } | VendorsError::Sdk { .. } => Self::Unavailable,
            VendorsError::Undecoded { .. } | VendorsError::Pagination { .. } => Self::Protocol,
        }
    }
}

pub(crate) fn causes(source: &(dyn error::Error + 'static)) -> impl fmt::Display { fmt::from_fn(move |line| write!(line, "{}", iter::successors(Some(source), |&cause| cause.source()).format(": "))) }

pub(crate) fn sdk<E: Into<Box<dyn error::Error + Send + Sync>>>(provider: Provider, operation: &'static str) -> impl Fn(E) -> VendorsError {
    move |source| VendorsError::Sdk { provider, operation, source: source.into() }
}
