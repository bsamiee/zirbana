use core::num::NonZero;
use std::error::Report;
use std::io;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use redis::{ErrorKind, RedisError};
use url::Host;
#[cfg(feature = "docker")]
use uuid::Uuid;
#[cfg(feature = "docker")]
use zirbana_docker::DockerError;

use crate::Login;
#[cfg(feature = "docker")]
use crate::container::Refusal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Subject {
    #[display("user `{_0}`")]
    User(String),
    #[display("namespace `{_0}`")]
    Namespace(String),
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ValkeyError {
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Independent(NEVec<Self>),
    #[error("could not connect to {host}:{port}")]
    Connection { host: Host<String>, port: NonZero<u16>, source: io::Error },
    #[error("could not sign in as `{user}`")]
    Login { user: String, source: RedisError },
    #[error("`{command}` failed{}", subject.as_ref().map_or_default(|subject| format!(" for {subject}")))]
    Command { command: &'static str, subject: Option<Subject>, source: RedisError },
    #[error("the login cannot read keys that begin with `{prefix}`. Let its user reach `~{prefix}*`")]
    Prefix { prefix: String, source: RedisError },
    #[error("the users last until the server restarts. It has no ACL file, and with a rewritten configuration it could load its modules twice and fail to start. Give it the setting `aclfile`")]
    Unsaved,
    #[error("could not copy the dataset of the server")]
    Snapshot { source: io::Error },
    #[error("could not write or read the exported keys")]
    Transfer { source: io::Error },
    #[cfg(feature = "docker")]
    #[error("the server config sets the option `{name}` itself. Take it out of the settings")]
    Configured { name: String },
    #[cfg(feature = "docker")]
    #[error("container `{container}` has no data of a server with `Storage::Durable`, which alone loads a copy when it starts")]
    NotDurable { container: String },
    #[cfg(feature = "docker")]
    #[error("the copy needs more memory than the {limit} bytes of container `{container}`. Raise its limit, or restore a smaller copy")]
    Memory { container: String, limit: u64, source: Box<DockerError> },
    #[cfg(feature = "docker")]
    #[error("restore {id} {refusal}")]
    Restore { id: Uuid, refusal: Refusal },
    #[cfg(feature = "docker")]
    #[error("the server stopped while it loaded the copy of restore {id}. Undo the restore to serve the former data again, or restore another copy under a new ID. Last output of the server:\n{log}")]
    Unloaded { id: Uuid, log: String, source: Box<DockerError> },
    #[cfg(feature = "docker")]
    #[error(transparent)]
    Docker(Box<DockerError>),
}

impl ValkeyError {
    pub fn kind(&self) -> io::ErrorKind {
        match self {
            Self::Independent(failures) => failures.first().kind(),
            Self::Connection { source, .. } | Self::Snapshot { source } | Self::Transfer { source } => source.kind(),
            Self::Login { .. } | Self::Prefix { .. } => io::ErrorKind::PermissionDenied,
            Self::Command { source, .. } if source.is_timeout() => io::ErrorKind::TimedOut,
            Self::Command { .. } => io::ErrorKind::Other,
            Self::Unsaved => io::ErrorKind::InvalidInput,
            #[cfg(feature = "docker")]
            Self::Configured { .. } | Self::NotDurable { .. } | Self::Memory { .. } | Self::Restore { .. } | Self::Unloaded { .. } => io::ErrorKind::InvalidInput,
            #[cfg(feature = "docker")]
            Self::Docker(source) => source.kind(),
        }
    }

    pub fn user(&self) -> Option<&str> { if let Self::Command { subject: Some(Subject::User(user)), .. } = self { Some(user) } else { None } }

    pub(crate) fn all(failures: impl IntoIterator<Item = Self>) -> Result<(), Self> {
        failures.into_iter().reduce(|first, next| Self::Independent(NEVec::from(first).into_nonempty_iter().chain([next]).collect())).map_or(Ok(()), Err)
    }

    pub(crate) fn command(command: &'static str) -> impl Fn(RedisError) -> Self { move |source| Self::Command { command, subject: None, source } }

    pub(crate) fn sign_in(login: Login<'_>) -> impl Fn(RedisError) -> Self {
        move |source| match source.kind() {
            ErrorKind::AuthenticationFailed | ErrorKind::Server(_) | ErrorKind::Extension => Self::Login { user: login.user.to_owned(), source },
            _ => Self::command("AUTH")(source),
        }
    }
}

impl From<ValkeyError> for NEVec<ValkeyError> {
    fn from(failure: ValkeyError) -> Self {
        match failure {
            ValkeyError::Independent(failures) => failures,
            failure => Self::new(failure),
        }
    }
}

#[cfg(feature = "docker")]
impl From<DockerError> for ValkeyError {
    fn from(source: DockerError) -> Self { Self::Docker(Box::new(source)) }
}
