use core::fmt::{self, Display};
use std::collections::BTreeMap;
use std::io::ErrorKind;

use jiff::Timestamp;
use reqwest::StatusCode;

use crate::certificate::CertificateError;
use crate::names::{Domain, InvalidName};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RequestError {
    #[error("the authority gave no whole answer")]
    Unanswered(#[from] reqwest::Error),
    #[error("the authority refuses the request: {problem}{}{}", listed(names), retry_at.map_or_default(|at| format!(". Repeat it after {at}")))]
    Refused { status: StatusCode, problem: Problem, names: BTreeMap<Domain, Problem>, retry_at: Option<Timestamp> },
    #[error("the order expired before its certificate was issued")]
    Expired,
    #[error("the authority offers no {0}")]
    Unsupported(String),
    #[error("the key of the external account is no base64url text")]
    Binding(#[from] base64::DecodeError),
    #[error(transparent)]
    Certificate(#[from] CertificateError),
    #[error("the authority does not follow the protocol")]
    Protocol(#[source] instant_acme::Error),
}

impl RequestError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Unanswered(source) if source.is_timeout() => ErrorKind::TimedOut,
            Self::Unanswered(_) | Self::Protocol(_) => ErrorKind::Other,
            Self::Refused { retry_at: Some(_), .. } => ErrorKind::ResourceBusy,
            Self::Refused { status, problem, .. } => match (*status, problem.kind) {
                (StatusCode::TOO_MANY_REQUESTS, _) => ErrorKind::ResourceBusy,
                (StatusCode::NOT_FOUND, _) => ErrorKind::NotFound,
                (StatusCode::CONFLICT, _) => ErrorKind::AlreadyExists,
                (status, None) if status.is_server_error() => ErrorKind::Other,
                (_, problem) => problem.map_or(ErrorKind::InvalidInput, ProblemKind::kind),
            },
            Self::Binding(_) => ErrorKind::InvalidInput,
            Self::Expired => ErrorKind::Interrupted,
            Self::Unsupported(_) => ErrorKind::Unsupported,
            Self::Certificate(source) => source.kind(),
        }
    }

    pub const fn retry_at(&self) -> Option<Timestamp> { if let Self::Refused { retry_at, .. } = self { *retry_at } else { None } }

    pub(super) fn refused(status: StatusCode, problem: instant_acme::Problem, retry_at: Option<Timestamp>) -> Self {
        let named = |part: &instant_acme::Subproblem| {
            let name = part.identifier.as_ref()?.authorized(false).to_string().parse().ok()?;
            Some((name, Problem::new(part.r#type.as_deref(), part.detail.clone())))
        };
        let names = problem.subproblems.iter().filter_map(named).collect();
        Self::Refused { status, problem: problem.into(), names, retry_at }
    }

    pub(super) const fn rejects_nonce(&self) -> bool { matches!(self, Self::Refused { problem: Problem { kind: Some(ProblemKind::BadNonce), .. }, .. }) }

    pub(super) const fn rejects_replacement(&self) -> bool {
        matches!(
            self,
            Self::Refused { problem: Problem { kind: Some(ProblemKind::AlreadyReplaced | ProblemKind::Malformed | ProblemKind::Unauthorized), .. }, .. }
                | Self::Protocol(instant_acme::Error::Other(_))
                | Self::Unsupported(_)
        )
    }
}

impl From<instant_acme::Error> for RequestError {
    fn from(source: instant_acme::Error) -> Self {
        match source {
            instant_acme::Error::Other(source) => source.downcast::<Self>().map_or_else(|source| Self::Protocol(instant_acme::Error::Other(source)), |error| *error),
            instant_acme::Error::Api(problem) => Self::refused(StatusCode::BAD_REQUEST, problem, None),
            instant_acme::Error::Unsupported(feature) => Self::Unsupported(feature.to_owned()),
            instant_acme::Error::KeyRejected => Self::Certificate(rcgen::Error::CouldNotParseKeyPair.into()),
            source => Self::Protocol(source),
        }
    }
}

impl From<InvalidName> for RequestError {
    fn from(source: InvalidName) -> Self { Self::Protocol(instant_acme::Error::Other(source.into())) }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{detail}")]
pub struct Problem {
    pub kind: Option<ProblemKind>,
    pub detail: String,
}

impl Problem {
    fn new(name: Option<&str>, detail: Option<String>) -> Self {
        let kind = name.and_then(|name| name.strip_prefix("urn:ietf:params:acme:error:")).and_then(|kind| kind.parse().ok());
        Self { kind, detail: detail.or_else(|| name.map(str::to_owned)).unwrap_or_else(|| "it gives no reason".to_owned()) }
    }
}

impl From<instant_acme::Problem> for Problem {
    fn from(problem: instant_acme::Problem) -> Self { Self::new(problem.r#type.as_deref(), problem.detail) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumString)]
#[strum(serialize_all = "camelCase")]
#[non_exhaustive]
pub enum ProblemKind {
    AccountDoesNotExist,
    AlreadyReplaced,
    BadNonce,
    Caa,
    Connection,
    Dns,
    ExternalAccountRequired,
    InvalidProfile,
    Malformed,
    OrderNotReady,
    RateLimited,
    RejectedIdentifier,
    ServerInternal,
    Unauthorized,
    UserActionRequired,
}

impl ProblemKind {
    const fn kind(self) -> ErrorKind {
        match self {
            Self::BadNonce | Self::OrderNotReady | Self::RateLimited => ErrorKind::ResourceBusy,
            Self::AccountDoesNotExist | Self::ExternalAccountRequired | Self::Unauthorized | Self::UserActionRequired => ErrorKind::PermissionDenied,
            Self::ServerInternal => ErrorKind::Other,
            Self::AlreadyReplaced | Self::Caa | Self::Connection | Self::Dns | Self::InvalidProfile | Self::Malformed | Self::RejectedIdentifier => ErrorKind::InvalidInput,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn listed(names: &BTreeMap<Domain, Problem>) -> impl Display { fmt::from_fn(|lines| names.iter().try_for_each(|(name, problem)| write!(lines, "\n{name}: {problem}"))) }
