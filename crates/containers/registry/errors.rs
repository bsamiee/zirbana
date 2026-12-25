use std::io;

use http::StatusCode;
use itertools::Itertools;
use oci_client::errors::OciDistributionError;
use oci_spec::image::{Digest, Platform, Sha256Digest};

use crate::credentials::{AuthConfig, CredentialError, Host};
use crate::index::Variant;
use crate::platforms;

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
    Unauthorized { reference: String, host: Host },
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
    #[error("the image has no variant that runs on {required} among {}", available.iter().format(", "))]
    Platform { required: String, available: Vec<String> },
    #[error("`{image}` is no artifact with one layer of files")]
    Artifact { image: String },
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl RegistryError {
    #[must_use]
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Unauthorized { .. } => Some(StatusCode::UNAUTHORIZED),
            Self::Request { source, .. } => match source.as_ref() {
                OciDistributionError::UnauthorizedError { .. } => Some(StatusCode::UNAUTHORIZED),
                OciDistributionError::RegistryError { code, .. } | OciDistributionError::ServerError { code, .. } | OciDistributionError::AuthenticationFailure { status: code, .. } =>
                    StatusCode::from_u16(*code).ok(),
                _ => None,
            },
            _ => None,
        }
    }

    pub(crate) fn is_unauthorized(&self) -> bool { matches!(self.status(), Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) }

    pub(crate) fn is_rate_limited(&self) -> bool { self.status() == Some(StatusCode::TOO_MANY_REQUESTS) }

    pub(crate) fn is_missing(&self) -> bool { self.status() == Some(StatusCode::NOT_FOUND) }

    pub(crate) fn is_untrusted(&self) -> bool { matches!(self, Self::Request { source, .. } if matches!(source.as_ref(), OciDistributionError::UntrustedTokenRealm { .. })) }

    pub(crate) fn is_transient(&self) -> bool {
        match (self.status(), self) {
            (Some(StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS), _) => true,
            (Some(status), _) => status.is_server_error() && status != StatusCode::NOT_IMPLEMENTED,
            (None, Self::Request { source, .. }) => match source.as_ref() {
                OciDistributionError::RequestError(broken) => !(broken.is_builder() || broken.is_redirect() || broken.is_connect()),
                OciDistributionError::TransportError(_) => true,
                _ => false,
            },
            (None, _) => false,
        }
    }

    pub(crate) fn platform(required: &Platform, variants: &[Variant]) -> Self {
        Self::Platform { required: platforms::display(required).to_string(), available: variants.iter().map(|variant| platforms::display(&variant.platform).to_string()).collect() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn digest(subject: &str, text: &str) -> Result<Digest, RegistryError> {
    let parsed = text.strip_prefix("sha256:").unwrap_or(text).parse::<Sha256Digest>();
    parsed.map(Digest::from).map_err(|source| RegistryError::Digest { subject: subject.to_owned(), found: text.to_owned(), source })
}
