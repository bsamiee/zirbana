use core::{error::Error, iter};
use std::io;

use http::StatusCode;
use itertools::Itertools;
use oci_client::errors::{OciDistributionError, OciError, OciErrorCode};
use oci_spec::image::{Digest, Platform, Sha256Digest};
use reqwest::Url;

use crate::credentials::{AuthConfig, CredentialError, Host};
use crate::{manifest::Variant, platforms};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RegistryError {
    #[error("`{image}` is no OCI image reference")]
    Reference { image: String, source: oci_spec::distribution::ParseError },
    #[error("could not configure the registry client")]
    Client { source: Box<OciDistributionError> },
    #[error("the registry request for `{reference}` failed")]
    Request { reference: String, source: Box<OciDistributionError> },
    #[error("registry `{host}` requires a sign-in for `{reference}`. Run `docker login {host}` or state its credential in `{}`", AuthConfig::VARIABLE)]
    Unauthorized { reference: String, host: Host, source: Box<OciDistributionError> },
    #[error(transparent)]
    Credential(#[from] CredentialError),
    #[error("`{subject}` states `{found}` where a digest belongs")]
    Digest { subject: String, found: String, source: oci_spec::OciSpecError },
    #[error("content for `{expected}` has digest `{found}`")]
    Content { expected: Digest, found: Digest },
    #[error("`{subject}` holds JSON of another shape")]
    Decode { subject: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("the OCI layout lacks `{entry}`")]
    Layout { entry: String },
    #[error("the image has no variant that runs on {} among {}", platforms::display(required), available.iter().map(|variant| platforms::display(&variant.platform)).format(", "))]
    Platform { required: Box<Platform>, available: Vec<Variant> },
    #[error("more than one image is for {}", platforms::display(platform))]
    DuplicatePlatform { platform: Box<Platform> },
    #[error("`{image}` is no artifact with one layer of files")]
    Artifact { image: String },
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl RegistryError {
    #[must_use]
    pub fn status(&self) -> Option<StatusCode> { self.answer().and_then(status) }

    #[must_use]
    pub fn refusal(&self) -> Option<Refusal> { self.answer().map(Refusal::from) }

    fn answer(&self) -> Option<&OciDistributionError> {
        match self {
            Self::Request { source, .. } | Self::Unauthorized { source, .. } => Some(source),
            Self::Reference { .. }
            | Self::Client { .. }
            | Self::Credential(_)
            | Self::Digest { .. }
            | Self::Content { .. }
            | Self::Decode { .. }
            | Self::Layout { .. }
            | Self::Platform { .. }
            | Self::DuplicatePlatform { .. }
            | Self::Artifact { .. }
            | Self::Io(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    Unauthorized,
    RateLimited,
    MissingManifest,
    UntrustedTokenService,
    Interrupted,
    Rejected,
}

impl From<&OciDistributionError> for Refusal {
    fn from(source: &OciDistributionError) -> Self {
        let names_manifest = |url: &str| Url::parse(url).is_ok_and(|url| url.path().rsplit('/').nth(1) == Some("manifests"));
        let is_absence = |error: &OciError| matches!(error.code, OciErrorCode::ManifestUnknown | OciErrorCode::NameUnknown | OciErrorCode::NotFound);
        match (source, status(source)) {
            (OciDistributionError::UntrustedTokenRealm { .. }, _) => Self::UntrustedTokenService,
            (OciDistributionError::RegistryError { envelope, .. }, Some(StatusCode::NOT_FOUND)) if !envelope.errors.is_empty() && envelope.errors.iter().all(is_absence) => Self::MissingManifest,
            (OciDistributionError::ServerError { url, .. }, Some(StatusCode::NOT_FOUND)) if names_manifest(url) => Self::MissingManifest,
            (_, Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) => Self::Unauthorized,
            (_, Some(StatusCode::TOO_MANY_REQUESTS)) => Self::RateLimited,
            (_, Some(StatusCode::NOT_IMPLEMENTED)) => Self::Rejected,
            (_, Some(status)) if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT => Self::Interrupted,
            (OciDistributionError::RequestError(broken), None) if !(broken.is_builder() || broken.is_redirect() || broken.is_connect() || is_unreadable(broken)) => Self::Interrupted,
            (OciDistributionError::TransportError(_), None) => Self::Interrupted,
            _ => Self::Rejected,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_unreadable(broken: &reqwest::Error) -> bool {
    let mut causes = iter::successors(broken.source(), |&cause| cause.source());
    causes.any(|cause| cause.downcast_ref().is_some_and(hyper::Error::is_parse))
}

fn status(source: &OciDistributionError) -> Option<StatusCode> {
    match source {
        OciDistributionError::UnauthorizedError { .. } => Some(StatusCode::UNAUTHORIZED),
        OciDistributionError::RegistryError { code, .. } | OciDistributionError::ServerError { code, .. } | OciDistributionError::AuthenticationFailure { status: code, .. } =>
            StatusCode::from_u16(*code).ok(),
        _ => None,
    }
}

pub(crate) fn digest(subject: &str, text: &str) -> Result<Digest, RegistryError> {
    let parsed = text.strip_prefix("sha256:").unwrap_or(text).parse::<Sha256Digest>();
    parsed.map(Digest::from).map_err(|source| RegistryError::Digest { subject: subject.to_owned(), found: text.to_owned(), source })
}
