use core::{error, fmt, iter};

use aws_sdk_ec2::error::{ProvideErrorMetadata, SdkError};
use google_cloud_gax::error::rpc::Code;
use itertools::Itertools;
use reqwest::{StatusCode, Url};
use sysexits::ExitCode;
use zirbana_document::identity::ZoneId;
use zirbana_document::names::Name;
use zirbana_document::secret::Secret;

use crate::account::Provider;
use crate::dns::{ChangeId, RecordKey};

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
    #[error(transparent)]
    Unconfirmed(Box<Self>),
    #[error("could not {operation} for `{zone}`: {}", causes(source.as_ref()))]
    Read { zone: ZoneId, operation: &'static str, source: Box<dyn error::Error + Send + Sync> },
    #[error("{provider} returned domain `{actual}` for `{zone}`")]
    Domain { provider: &'static str, zone: ZoneId, actual: String },
    #[error("{provider} returned no {field} for `{zone}`")]
    Unreported { provider: &'static str, zone: ZoneId, field: &'static str },
    #[error("{provider} returned locator `{actual}` for `{zone}`, where `{expected}` was requested")]
    Locator { provider: &'static str, zone: ZoneId, expected: String, actual: String },
    #[error("Cloudflare returned {count} zones for `{zone}`{scope}", scope = account.as_ref().map_or_else(String::new, |account| format!(" in account `{account}`")))]
    CloudflareZones { zone: ZoneId, account: Option<String>, count: usize },
    #[error("credential selection could not supply the fields for `{zone}`")]
    Credential { zone: ZoneId },
    #[error("could not {operation}: {source}")]
    Provider { operation: &'static str, source: Box<dyn error::Error + Send + Sync> },
    #[error("the record set above {0} is empty")]
    Empty(hickory_resolver::proto::rr::Name),
    #[error("record set {0} has conflicting values")]
    Mixed(RecordKey),
    #[error("record set {0} occurs more than once")]
    Duplicate(RecordKey),
    #[error("DNS reconciliation does not support record set {0}")]
    UnsupportedRecord(RecordKey),
    #[error("record set {0} is outside the selected zone")]
    OutsideZone(RecordKey),
    #[error("external DNS is managed outside the engine")]
    External,
    #[error("DNS zone {0} is already present in the selected account")]
    OccupiedZone(ZoneId),
    #[error("DNS zone {0} has more than one matching public authority")]
    AmbiguousZone(ZoneId),
    #[error("DNS zone {0} is absent from the selected account")]
    MissingZone(ZoneId),
    #[error("DNS zone {0} needs an explicit provider account for creation")]
    MissingZoneAccount(ZoneId),
    #[error("record set {0} conflicts with independent DNS ownership or has drifted")]
    Conflict(RecordKey),
    #[error("the selected DNS authority changed after planning")]
    AuthorityChanged,
    #[error("record set {0} changed after planning")]
    Stale(RecordKey),
    #[error("record set {0} is missing provider identity or data")]
    Missing(RecordKey),
    #[error("the provider finished {count} DNS operations before an error: {source}", count = completed.len())]
    Partial { completed: Vec<ChangeId>, source: Box<Self> },
    #[error("{provider} cannot use {resource}: {reason}")]
    Configuration { provider: Provider, resource: String, reason: &'static str },
    #[error("{provider} returned more than one native resource for {resource}")]
    Ambiguous { provider: Provider, resource: String },
    #[error("{provider} returned incomplete identity or address data for {resource}")]
    Incomplete { provider: Provider, resource: String },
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
    Sdk { provider: Provider, operation: &'static str, status: Option<StatusCode>, code: Option<String>, source: Box<dyn error::Error + Send + Sync> },
}

impl VendorsError {
    #[must_use]
    pub const fn rejected(&self) -> bool { !matches!(self, Self::Unconfirmed(_) | Self::Partial { .. }) }

    pub(crate) fn unconfirmed(self) -> Self {
        match self {
            Self::Unconfirmed(_) | Self::Partial { .. } => self,
            _ => Self::Unconfirmed(Box::new(self)),
        }
    }

    pub(crate) fn mutation(self) -> Self {
        let rejected = match &self {
            Self::Unconfirmed(_)
            | Self::Partial { .. }
            | Self::Client(_)
            | Self::Exchange { failed: Exchange::Token, .. }
            | Self::Sdk { operation: "build API request", .. }
            | Self::MissingCredential { .. }
            | Self::Configuration { .. }
            | Self::Capacity { .. } => true,
            Self::Sdk { source, .. } | Self::Read { source, .. } | Self::Provider { source, .. } if unsent(source.as_ref()) => true,
            _ => self.status().is_some_and(|status| status.is_client_error() && !matches!(status, StatusCode::REQUEST_TIMEOUT | StatusCode::CONFLICT)),
        };
        if rejected { self } else { self.unconfirmed() }
    }

    #[must_use]
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Answered { status, .. } => Some(*status),
            Self::Unconfirmed(source) | Self::Partial { source, .. } => source.status(),
            Self::Sdk { status, .. } => *status,
            Self::Read { source, .. } | Self::Provider { source, .. } => native_status(source.as_ref()),
            _ => None,
        }
    }
}

fn native_status(source: &(dyn error::Error + 'static)) -> Option<StatusCode> {
    let azure = source.downcast_ref::<azure_core::Error>().and_then(azure_core::Error::http_status).map(u16::from).and_then(|status| StatusCode::from_u16(status).ok());
    azure.or_else(|| {
        let error = source.downcast_ref::<google_cloud_gax::error::Error>()?;
        error.http_status_code().and_then(|status| StatusCode::from_u16(status).ok()).or_else(|| match error.status()?.code {
            Code::InvalidArgument | Code::OutOfRange => Some(StatusCode::BAD_REQUEST),
            Code::Unauthenticated => Some(StatusCode::UNAUTHORIZED),
            Code::PermissionDenied => Some(StatusCode::FORBIDDEN),
            Code::NotFound => Some(StatusCode::NOT_FOUND),
            Code::AlreadyExists | Code::Aborted => Some(StatusCode::CONFLICT),
            Code::FailedPrecondition => Some(StatusCode::PRECONDITION_FAILED),
            Code::ResourceExhausted => Some(StatusCode::TOO_MANY_REQUESTS),
            Code::DeadlineExceeded => Some(StatusCode::GATEWAY_TIMEOUT),
            Code::Unavailable => Some(StatusCode::SERVICE_UNAVAILABLE),
            _ => None,
        })
    })
}

fn unsent(source: &(dyn error::Error + 'static)) -> bool {
    source.downcast_ref::<azure_core::Error>().is_some_and(|error| matches!(error.kind(), azure_core::error::ErrorKind::Connection | azure_core::error::ErrorKind::Credential))
        || source.downcast_ref::<google_cloud_gax::error::Error>().is_some_and(|error| error.is_binding() || error.is_serialization())
}

impl From<&VendorsError> for ExitCode {
    fn from(value: &VendorsError) -> Self {
        match value {
            VendorsError::Client(_) => Self::Software,
            VendorsError::Exchange { failed: Exchange::Token, .. }
            | VendorsError::Capacity { .. }
            | VendorsError::MissingCredential { .. }
            | VendorsError::Credential { .. }
            | VendorsError::Configuration { .. }
            | VendorsError::MissingZoneAccount(_) => Self::Config,
            _ if matches!(value.status(), Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) => Self::NoPerm,
            VendorsError::Unconfirmed(source) | VendorsError::Partial { source, .. } => Self::from(source.as_ref()),
            VendorsError::Unreported { .. } | VendorsError::Incomplete { .. } | VendorsError::Missing(_) | VendorsError::Undecoded { .. } | VendorsError::Pagination { .. } => Self::Protocol,
            VendorsError::Domain { .. }
            | VendorsError::Locator { .. }
            | VendorsError::CloudflareZones { .. }
            | VendorsError::Ambiguous { .. }
            | VendorsError::Empty(_)
            | VendorsError::Mixed(_)
            | VendorsError::Duplicate(_)
            | VendorsError::UnsupportedRecord(_)
            | VendorsError::OutsideZone(_)
            | VendorsError::External
            | VendorsError::OccupiedZone(_)
            | VendorsError::AmbiguousZone(_)
            | VendorsError::MissingZone(_)
            | VendorsError::Conflict(_)
            | VendorsError::AuthorityChanged
            | VendorsError::Stale(_)
            | VendorsError::MissingOffering { .. }
            | VendorsError::MissingInstance { .. }
            | VendorsError::Answered { call: Call::Doppler { .. }, status: StatusCode::NOT_FOUND, .. } => Self::DataErr,
            VendorsError::Read { .. } | VendorsError::Provider { .. } | VendorsError::Exchange { failed: Exchange::Answer, .. } | VendorsError::Sdk { .. } | VendorsError::Answered { .. } =>
                Self::Unavailable,
        }
    }
}

pub(crate) fn causes(source: &(dyn error::Error + 'static)) -> impl fmt::Display { fmt::from_fn(move |line| write!(line, "{}", iter::successors(Some(source), |&cause| cause.source()).format(": "))) }

pub(crate) fn sdk<E: Into<Box<dyn error::Error + Send + Sync>>>(provider: Provider, operation: &'static str) -> impl Fn(E) -> VendorsError {
    move |source| {
        let source = source.into();
        let status = native_status(source.as_ref());
        let code = source
            .downcast_ref::<azure_core::Error>()
            .and_then(|error| match error.kind() {
                azure_core::error::ErrorKind::HttpResponse { error_code, .. } => error_code.clone(),
                _ => None,
            })
            .or_else(|| source.downcast_ref::<google_cloud_gax::error::Error>()?.status().map(|report| report.code.name().to_owned()));
        VendorsError::Sdk { provider, operation, status, code, source }
    }
}

pub(crate) fn aws_error<E>(operation: &'static str) -> impl Fn(SdkError<E>) -> VendorsError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    move |source| {
        let code = source.as_service_error().and_then(ProvideErrorMetadata::code);
        let status = match code {
            Some("AuthFailure" | "InvalidClientTokenId" | "UnrecognizedClientException" | "ExpiredToken" | "ExpiredTokenException") => Some(StatusCode::UNAUTHORIZED),
            Some("UnauthorizedOperation" | "AccessDenied" | "AccessDeniedException") => Some(StatusCode::FORBIDDEN),
            _ => source.raw_response().and_then(|response| StatusCode::from_u16(response.status().as_u16()).ok()),
        };
        VendorsError::Sdk { provider: Provider::Aws, operation, status, code: code.map(str::to_owned), source: Box::new(source) }
    }
}

pub(crate) fn aws_mutation<E>(operation: &'static str) -> impl Fn(SdkError<E>) -> VendorsError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    move |source| {
        let rejected = matches!(source, SdkError::ConstructionFailure(_))
            || matches!(
                source.as_service_error().and_then(ProvideErrorMetadata::code),
                Some("InsufficientInstanceCapacity" | "InstanceLimitExceeded" | "VcpuLimitExceeded" | "InsufficientFreeAddressesInSubnet")
            );
        let error = aws_error(operation)(source);
        if rejected { error } else { error.mutation() }
    }
}
