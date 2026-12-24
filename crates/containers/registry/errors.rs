use std::io;
use std::path::PathBuf;

use docker_credential::CredentialRetrievalError;
use itertools::Itertools;
use oci_client::errors::{OciDistributionError, OciErrorCode};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};

use crate::credentials::Host;
use crate::index::Variant;
use crate::platforms;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("`{image}` is no OCI image reference")]
    Reference { image: String, source: oci_spec::distribution::ParseError },
    #[error("could not configure the registry client")]
    Client { source: Box<OciDistributionError> },
    #[error("the registry request for `{reference}` failed")]
    Request { reference: String, source: Box<OciDistributionError> },
    #[error("registry `{host}` requires a credential to read `{reference}`")]
    Unauthorized { reference: String, host: Host },
    #[error("the credential for registry `{host}` cannot be read")]
    Credential { host: Host, source: CredentialRetrievalError },
    #[error("`{subject}` states `{found}` where a digest belongs")]
    Digest { subject: String, found: String, source: oci_spec::OciSpecError },
    #[error("content for `{expected}` has digest `{found}`")]
    Content { expected: Digest, found: Digest },
    #[error("`{subject}` holds JSON of another shape")]
    Decode { subject: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("the OCI layout {} lacks content that its index names", path.as_ref().map_or_else(|| "archive".to_owned(), |path| format!("at `{}`", path.display())))]
    Layout { path: Option<PathBuf> },
    #[error("the image has no single variant for {required} among {}", available.iter().format(", "))]
    Platform { required: String, available: Vec<String> },
    #[error("`{image}` is an index of images where one image belongs")]
    Index { image: String },
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl RegistryError {
    #[must_use]
    pub fn is_unauthorized(&self) -> bool {
        match self {
            Self::Unauthorized { .. } => true,
            Self::Request { source, .. } =>
                status(source).is_some_and(|code| matches!(code, 401 | 403))
                    || matches!(source.as_ref(), OciDistributionError::UnauthorizedError { .. })
                    || states(source, |code| matches!(code, OciErrorCode::Unauthorized | OciErrorCode::Denied)),
            _ => false,
        }
    }

    #[must_use]
    pub fn is_rate_limited(&self) -> bool { matches!(self, Self::Request { source, .. } if is_rate_limited(source)) }

    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Request { source, .. } if is_rate_limited(source)
            || matches!(status(source), Some(408 | 500 | 502..=504))
            || matches!(source.as_ref(), OciDistributionError::RequestError(_) | OciDistributionError::TransportError(_)))
    }

    #[must_use]
    pub fn is_missing(&self) -> bool { matches!(self, Self::Request { source, .. } if status(source) == Some(404) || matches!(source.as_ref(), OciDistributionError::ImageManifestNotFoundError(_))) }

    pub(crate) fn platform(required: &Platform, variants: &[Variant]) -> Self {
        Self::Platform { required: platforms::display(required).to_string(), available: variants.iter().map(|variant| platforms::display(&variant.platform).to_string()).collect() }
    }

    pub(crate) fn request(reference: &Reference, source: OciDistributionError) -> Self { Self::Request { reference: reference.whole(), source: Box::new(source) } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn digest(subject: &str, text: &str) -> Result<Digest, RegistryError> {
    text.parse().map_err(|source| RegistryError::Digest { subject: subject.to_owned(), found: text.to_owned(), source })
}

pub(crate) fn is_rate_limited(source: &OciDistributionError) -> bool { status(source) == Some(429) || states(source, |code| matches!(code, OciErrorCode::Toomanyrequests)) }

const fn status(source: &OciDistributionError) -> Option<u16> {
    match source {
        OciDistributionError::AuthenticationFailure { status: code, .. } | OciDistributionError::RegistryError { code, .. } | OciDistributionError::ServerError { code, .. } => Some(*code),
        _ => None,
    }
}

fn states(source: &OciDistributionError, expected: impl Fn(&OciErrorCode) -> bool) -> bool {
    matches!(source, OciDistributionError::RegistryError { envelope, .. } if envelope.errors.iter().any(|error| expected(&error.code)))
}
