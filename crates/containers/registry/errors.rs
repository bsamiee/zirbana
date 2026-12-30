use core::{error::Error, fmt::Display, iter, time::Duration};
use std::io::{self, ErrorKind};

use http::StatusCode;
use itertools::Itertools;
use oci_client::errors::{OciDistributionError, OciError, OciErrorCode};
use oci_spec::image::{Digest, Platform};
use reqwest::Url;

use crate::credentials::{AuthConfig, CredentialError, Host};
use crate::platforms;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RegistryError {
    #[error("`{image}` is no OCI image reference")]
    Reference { image: String, source: oci_spec::distribution::ParseError },
    #[error("could not configure the connection to registry `{host}`")]
    Connection { host: Host, source: reqwest::Error },
    #[error("the registry request for `{reference}` failed")]
    Request { reference: String, source: Box<OciDistributionError> },
    #[error("registry `{host}` requires a sign-in for `{repository}`. Run `docker login {host}` or state its credential in `{}`", AuthConfig::VARIABLE)]
    Unauthorized { host: Host, repository: String },
    #[error("registry `{host}` limits its requests{}", retry_after.map_or_default(|pause| format!(". Ask again in {} seconds", pause.as_secs())))]
    RateLimited { host: Host, retry_after: Option<Duration> },
    #[error("the token service {realm} of registry `{host}` answered with {status}")]
    TokenService { host: Host, realm: Box<Url>, status: StatusCode },
    #[error("registry `{host}` sends logins to {realm}, which is not encrypted. State the registry as `Connection::Http` if it is trusted without encryption")]
    UnencryptedTokenService { host: Host, realm: Box<Url> },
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
    #[error("the image has no variant that runs on {} among {}", platforms::display(required), available.iter().map(platforms::display).format(", "))]
    Platform { required: Box<Platform>, available: Vec<Platform> },
    #[error("more than one image is for {}", platforms::display(platform))]
    DuplicatePlatform { platform: Box<Platform> },
    #[error("`{image}` is an index, where a single image or artifact belongs")]
    Artifact { image: String },
    #[error("{} manifests are left in the repository", left.len())]
    Removal { left: Vec<Digest>, source: Box<Self> },
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl RegistryError {
    pub(crate) fn refused(subject: &impl Display) -> impl Fn(OciDistributionError) -> Self {
        move |source| {
            let source = match source {
                OciDistributionError::TransportError(broken) => match broken.downcast::<Self>() {
                    Ok(raised) => return *raised,
                    Err(broken) => broken.downcast::<reqwest::Error>().map_or_else(OciDistributionError::TransportError, |broken| OciDistributionError::RequestError(*broken)),
                },
                answered => answered,
            };
            Self::Request { reference: subject.to_string(), source: Box::new(source) }
        }
    }

    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Io(source) => source.kind(),
            Self::Credential(source) => source.kind(),
            Self::Removal { source, .. } => source.kind(),
            Self::Request { source, .. } => request_kind(source),
            Self::TokenService { status, .. } => match refusal_kind(status.as_u16(), &[]) {
                ErrorKind::NotFound => ErrorKind::Other,
                kind => kind,
            },
            Self::RateLimited { .. } => ErrorKind::ResourceBusy,
            Self::Unauthorized { .. } => ErrorKind::PermissionDenied,
            Self::Content { .. } | Self::Decode { .. } | Self::Digest { .. } | Self::Layout { .. } => ErrorKind::InvalidData,
            Self::Artifact { .. } | Self::Connection { .. } | Self::DuplicatePlatform { .. } | Self::Platform { .. } | Self::Reference { .. } | Self::UnencryptedTokenService { .. } =>
                ErrorKind::InvalidInput,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn request_kind(source: &OciDistributionError) -> ErrorKind {
    match source {
        OciDistributionError::UnauthorizedError { .. } => ErrorKind::PermissionDenied,
        OciDistributionError::RegistryError { code, envelope, .. } => refusal_kind(*code, &envelope.errors),
        OciDistributionError::ServerError { code, .. } => refusal_kind(*code, &[]),
        OciDistributionError::RequestError(broken) if broken.is_builder() || broken.is_redirect() || broken.is_connect() || is_unreadable(broken) => ErrorKind::Other,
        OciDistributionError::RequestError(_) | OciDistributionError::TransportError(_) => ErrorKind::Interrupted,
        _ => ErrorKind::Other,
    }
}

fn refusal_kind(status: u16, reasons: &[OciError]) -> ErrorKind {
    let is_absence = |reason: &OciError| matches!(reason.code, OciErrorCode::BlobUnknown | OciErrorCode::ManifestUnknown | OciErrorCode::NameUnknown | OciErrorCode::NotFound);
    match StatusCode::from_u16(status) {
        _ if reasons.iter().any(|reason| reason.code == OciErrorCode::Unsupported) => ErrorKind::Unsupported,
        Ok(StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED) => ErrorKind::Unsupported,
        Ok(StatusCode::NOT_FOUND) if reasons.iter().all(is_absence) => ErrorKind::NotFound,
        Ok(StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNPROCESSABLE_ENTITY) => ErrorKind::InvalidInput,
        Ok(StatusCode::TOO_MANY_REQUESTS) => ErrorKind::ResourceBusy,
        Ok(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => ErrorKind::PermissionDenied,
        Ok(status) if status == StatusCode::REQUEST_TIMEOUT || status.is_server_error() => ErrorKind::Interrupted,
        _ => ErrorKind::Other,
    }
}

fn is_unreadable(broken: &reqwest::Error) -> bool {
    let mut causes = iter::successors(broken.source(), |&cause| cause.source());
    causes.any(|cause| cause.downcast_ref().is_some_and(hyper::Error::is_parse))
}
