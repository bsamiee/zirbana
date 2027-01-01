use core::fmt::Display;
use std::io::ErrorKind;

use instant_acme::Problem;
use jiff::Timestamp;
use reqwest::StatusCode;

use crate::certificate::CertificateError;
use crate::names::InvalidName;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RequestError {
    #[error("the authority gave no whole answer")]
    Unanswered(#[from] reqwest::Error),
    #[error("the authority refuses the request: {}{}", explained(problem), retry_at.map_or_default(|at| format!(". Repeat it after {at}")))]
    Refused { status: StatusCode, problem: Problem, retry_at: Option<Timestamp> },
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
            Self::Refused { status, problem, .. } => match (*status, ProblemKind::of(problem)) {
                (StatusCode::NOT_FOUND, _) => ErrorKind::NotFound,
                (StatusCode::CONFLICT, _) => ErrorKind::AlreadyExists,
                (StatusCode::TOO_MANY_REQUESTS, _) | (_, Some(ProblemKind::BadNonce | ProblemKind::OrderNotReady | ProblemKind::RateLimited)) => ErrorKind::ResourceBusy,
                (_, Some(ProblemKind::AccountDoesNotExist | ProblemKind::ExternalAccountRequired | ProblemKind::Unauthorized | ProblemKind::UserActionRequired)) => ErrorKind::PermissionDenied,
                (_, Some(ProblemKind::ServerInternal)) => ErrorKind::Other,
                (status, None) if status.is_server_error() => ErrorKind::Other,
                (_, Some(ProblemKind::AlreadyReplaced | ProblemKind::Malformed) | None) => ErrorKind::InvalidInput,
            },
            Self::Binding(_) => ErrorKind::InvalidInput,
            Self::Expired => ErrorKind::Interrupted,
            Self::Unsupported(_) => ErrorKind::Unsupported,
            Self::Certificate(source) => source.kind(),
        }
    }

    pub const fn retry_at(&self) -> Option<Timestamp> { if let Self::Refused { retry_at, .. } = self { *retry_at } else { None } }

    pub(super) fn is_refused_as(&self, kinds: &[ProblemKind]) -> bool { matches!(self, Self::Refused { problem, .. } if ProblemKind::of(problem).is_some_and(|kind| kinds.contains(&kind))) }
}

impl From<instant_acme::Error> for RequestError {
    fn from(source: instant_acme::Error) -> Self {
        match source {
            instant_acme::Error::Other(source) => source.downcast::<Self>().map_or_else(|source| Self::Protocol(instant_acme::Error::Other(source)), |error| *error),
            instant_acme::Error::Api(problem) => Self::Refused { status: StatusCode::BAD_REQUEST, problem, retry_at: None },
            instant_acme::Error::Unsupported(feature) => Self::Unsupported(feature.to_owned()),
            instant_acme::Error::KeyRejected => Self::Certificate(rcgen::Error::CouldNotParseKeyPair.into()),
            source => Self::Protocol(source),
        }
    }
}

impl From<InvalidName> for RequestError {
    fn from(source: InvalidName) -> Self { Self::Protocol(instant_acme::Error::Other(source.into())) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumString)]
#[strum(serialize_all = "camelCase")]
pub(super) enum ProblemKind {
    AccountDoesNotExist,
    AlreadyReplaced,
    BadNonce,
    ExternalAccountRequired,
    Malformed,
    OrderNotReady,
    RateLimited,
    ServerInternal,
    Unauthorized,
    UserActionRequired,
}

impl ProblemKind {
    fn of(problem: &Problem) -> Option<Self> { problem.r#type.as_deref()?.strip_prefix("urn:ietf:params:acme:error:")?.parse().ok() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn explained(Problem { r#type, detail, subproblems, .. }: &Problem) -> impl Display {
    let reason = detail.as_deref().or(r#type.as_deref()).unwrap_or("it gives no reason");
    let names = subproblems.iter().filter_map(|part| Some((part.identifier.as_ref()?.authorized(false).to_string(), part.detail.as_ref().or(part.r#type.as_ref())?)));
    names.fold(reason.to_owned(), |text, (name, reason)| format!("{text}\n{name}: {reason}"))
}
