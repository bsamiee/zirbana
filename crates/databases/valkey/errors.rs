use core::num::NonZero;
use std::io;

use redis::{ErrorKind, RedisError};
use url::Host;
#[cfg(feature = "docker")]
use uuid::Uuid;
#[cfg(feature = "docker")]
use zirbana_docker::DockerError;

use crate::Login;
#[cfg(feature = "docker")]
use crate::container::Stage;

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
    #[error("container `{container}` runs no server with `Storage::Durable`, which alone loads a copy when it starts")]
    NotDurable { container: String },
    #[cfg(feature = "docker")]
    #[error("the copy needs more memory than the {limit} bytes of container `{container}`. Raise its limit, or restore a smaller copy")]
    Memory { container: String, limit: u64, source: Box<DockerError> },
    #[cfg(feature = "docker")]
    #[error("restore {id} {stage}. {}", stage.remedy())]
    Restore { id: Uuid, stage: Stage },
    #[cfg(feature = "docker")]
    #[error("the server stopped while it loaded the copy of restore {id}. Undo the restore to serve the former data again, or restore another copy under a new ID. Last output of the server:\n{log}")]
    Unloaded { id: Uuid, log: String, source: Box<DockerError> },
    #[cfg(feature = "docker")]
    #[error(transparent)]
    Docker(Box<DockerError>),
}

impl ValkeyError {
    #[must_use]
    pub fn kind(&self) -> io::ErrorKind {
        match self {
            Self::Connection { source, .. } | Self::Snapshot { source } | Self::Transfer { source } => source.kind(),
            Self::Login { .. } | Self::Prefix { .. } => io::ErrorKind::PermissionDenied,
            Self::Command { source, .. } if source.is_timeout() => io::ErrorKind::TimedOut,
            Self::Command { .. } => io::ErrorKind::Other,
            #[cfg(feature = "docker")]
            Self::Docker(source) => source.kind(),
            _ => io::ErrorKind::InvalidInput,
        }
    }

    pub(crate) fn command(command: &'static str) -> impl Fn(RedisError) -> Self { move |source| Self::Command { command, subject: None, source } }

    pub(crate) fn sign_in(login: Login<'_>) -> impl Fn(RedisError) -> Self {
        move |source| match source.kind() {
            ErrorKind::AuthenticationFailed | ErrorKind::Server(_) | ErrorKind::Extension => Self::Login { user: login.user.to_owned(), source },
            _ => Self::command("AUTH")(source),
        }
    }
}

#[cfg(feature = "docker")]
impl From<DockerError> for ValkeyError {
    fn from(source: DockerError) -> Self { Self::Docker(Box::new(source)) }
}
