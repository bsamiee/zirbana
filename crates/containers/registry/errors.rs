use core::error::Error;
use core::{fmt, iter};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use docker_credential::CredentialRetrievalError;
use itertools::Itertools;
use oci_client::errors::{DigestError, OciDistributionError, OciErrorCode};
use oci_spec::image::{Digest, Platform};

use crate::credentials::{AuthConfig, Host};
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
    #[error("registry `{host}` requires a sign-in for `{reference}`. Run `docker login {host}` or state its credential in `{}`", AuthConfig::VARIABLE)]
    Unauthorized { reference: String, host: Host },
    #[error("the credential for registry `{host}` cannot be read from {}. Check {}", origin(file.as_deref()), remedy(host, source))]
    Credential { host: Host, file: Option<Box<Path>>, source: CredentialRetrievalError },
    #[error("`{subject}` states `{found}` where a digest belongs")]
    Digest { subject: String, found: String, source: oci_spec::OciSpecError },
    #[error("content for `{expected}` has digest `{found}`")]
    Content { expected: Digest, found: Digest },
    #[error("`{subject}` holds JSON of another shape")]
    Decode { subject: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("the OCI layout `{}` lacks `{}`", path.display(), entry.display())]
    Layout { path: PathBuf, entry: PathBuf },
    #[error("the image has no variant that runs on {required} among {}", available.iter().format(", "))]
    Platform { required: String, available: Vec<String> },
    #[error("{} are both images for {platform}, and an index names one", images.iter().format(" and "))]
    Repeated { platform: String, images: [String; 2] },
    #[error("`{image}` is no image that a platform runs")]
    Unrunnable { image: Digest },
    #[error("`{image}` is an index of images where one image belongs")]
    Index { image: String },
    #[error(transparent)]
    Shared(#[from] Arc<Self>),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl RegistryError {
    #[must_use]
    pub fn is_unauthorized(&self) -> bool { self.failure() == Failure::Unauthorized }

    #[must_use]
    pub fn is_rate_limited(&self) -> bool { self.failure() == Failure::Limited }

    #[must_use]
    pub fn is_transient(&self) -> bool { matches!(self.failure(), Failure::Limited | Failure::Interrupted) }

    #[must_use]
    pub fn is_missing(&self) -> bool { self.failure() == Failure::Missing }

    pub(crate) fn platform(required: &Platform, variants: &[Variant]) -> Self {
        Self::Platform { required: platforms::display(required).to_string(), available: variants.iter().map(|variant| platforms::display(&variant.platform).to_string()).collect() }
    }

    pub(crate) fn repeated(images: [&Variant; 2]) -> Self {
        let [Variant { platform, .. }, _] = images;
        Self::Repeated { platform: platforms::display(platform).to_string(), images: images.map(|variant| variant.manifest.to_string()) }
    }

    fn failure(&self) -> Failure {
        match self {
            Self::Unauthorized { .. } => Failure::Unauthorized,
            Self::Request { source, .. } => source.as_ref().into(),
            Self::Shared(held) => held.failure(),
            _ => Failure::Final,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    Unauthorized,
    Limited,
    Missing,
    Interrupted,
    Final,
}

impl Failure {
    const fn answered(status: u16) -> Self {
        match status {
            401 | 403 => Self::Unauthorized,
            404 => Self::Missing,
            429 => Self::Limited,
            408 | 500 | 502..=599 => Self::Interrupted,
            _ => Self::Final,
        }
    }

    const fn stated(code: &OciErrorCode) -> Option<Self> {
        match code {
            OciErrorCode::Unauthorized | OciErrorCode::Denied => Some(Self::Unauthorized),
            OciErrorCode::Toomanyrequests => Some(Self::Limited),
            _ => None,
        }
    }

    const fn exchanged(kind: ErrorKind) -> Option<Self> {
        match kind {
            ErrorKind::BrokenPipe
            | ErrorKind::ConnectionAborted
            | ErrorKind::ConnectionRefused
            | ErrorKind::ConnectionReset
            | ErrorKind::HostUnreachable
            | ErrorKind::Interrupted
            | ErrorKind::NetworkDown
            | ErrorKind::NetworkUnreachable
            | ErrorKind::NotConnected
            | ErrorKind::TimedOut
            | ErrorKind::UnexpectedEof => Some(Self::Interrupted),
            ErrorKind::Other => None,
            _ => Some(Self::Final),
        }
    }

    fn caused(error: &(dyn Error + 'static)) -> Self {
        let decided = iter::successors(Some(error), |held| cause(*held)).find_map(|held| match (held.downcast_ref::<OciDistributionError>(), held.downcast_ref::<io::Error>()) {
            (Some(nested), _) => Some(nested.into()),
            (_, Some(nested)) => Self::exchanged(nested.kind()),
            _ => held.is::<DigestError>().then_some(Self::Final),
        });
        decided.unwrap_or(Self::Interrupted)
    }
}

impl From<&OciDistributionError> for Failure {
    fn from(source: &OciDistributionError) -> Self {
        match source {
            OciDistributionError::UnauthorizedError { .. } => Self::Unauthorized,
            OciDistributionError::ImageManifestNotFoundError(_) => Self::Missing,
            OciDistributionError::RegistryError { code, envelope, .. } => envelope.errors.iter().find_map(|error| Self::stated(&error.code)).unwrap_or(Self::answered(*code)),
            OciDistributionError::ServerError { code, .. } => Self::answered(*code),
            OciDistributionError::AuthenticationFailure { status, .. } if *status != 404 => Self::answered(*status),
            OciDistributionError::RequestError(refused) if refused.is_builder() || refused.is_redirect() || refused.is_dns() => Self::Final,
            OciDistributionError::RequestError(refused) => Self::caused(refused),
            OciDistributionError::TransportError(refused) => Self::caused(refused.as_ref()),
            OciDistributionError::IoError(refused) => Self::caused(refused),
            _ => Self::Final,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn digest(subject: &str, text: &str) -> Result<Digest, RegistryError> {
    text.parse().map_err(|source| RegistryError::Digest { subject: subject.to_owned(), found: text.to_owned(), source })
}

fn origin(file: Option<&Path>) -> impl fmt::Display {
    fmt::from_fn(move |out| match file {
        Some(file) => write!(out, "`{}`", file.display()),
        None => out.write_str("the stated Docker configuration"),
    })
}

fn remedy(host: &Host, source: &CredentialRetrievalError) -> impl fmt::Display {
    fmt::from_fn(move |out| match source {
        CredentialRetrievalError::HelperCommunicationError | CredentialRetrievalError::MalformedHelperResponse | CredentialRetrievalError::HelperFailure { .. } =>
            write!(out, "that the credential helper it names for `{host}` is installed and answers in time without a prompt"),
        CredentialRetrievalError::CredentialDecodingError | CredentialRetrievalError::CredentialMismatchError => write!(out, "the entry of `{host}`, which `docker login {host}` writes again"),
        CredentialRetrievalError::ConfigReadError | CredentialRetrievalError::ConfigNotFound | CredentialRetrievalError::NoCredentialConfigured =>
            out.write_str("that it is JSON in which each entry of `auths` is an object"),
    })
}

fn cause<'held>(error: &'held (dyn Error + 'static)) -> Option<&'held (dyn Error + 'static)> {
    match error.downcast_ref::<io::Error>().and_then(io::Error::get_ref) {
        Some(inner) => Some(inner),
        None => error.source(),
    }
}
