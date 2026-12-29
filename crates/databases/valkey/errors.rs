use core::num::NonZero;
use std::io;

use redis::RedisError;
use url::Host;
#[cfg(feature = "docker")]
use uuid::Uuid;
#[cfg(feature = "docker")]
use zirbana_docker::DockerError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ValkeyError {
    #[error("could not connect to {host}:{port}")]
    Connection { host: Host<String>, port: NonZero<u16>, source: RedisError },
    #[error("could not sign in as `{user}`")]
    Login { user: String, source: RedisError },
    #[error("`{command}` failed{}", user.as_ref().map_or_default(|user| format!(" for user `{user}`")))]
    Command { command: &'static str, user: Option<String>, source: RedisError },
    #[error("the users last until the server restarts. It has no ACL file, and with a rewritten configuration it could load its modules twice and fail to start. Give it the setting `aclfile`")]
    Unsaved,
    #[error("could not erase the keys of namespace `{namespace}`")]
    Erasure { namespace: String, source: RedisError },
    #[error("could not copy the dataset of the server")]
    Snapshot { source: io::Error },
    #[error("could not write or read the exported keys")]
    Transfer { source: io::Error },
    #[cfg(feature = "docker")]
    #[error("container `{container}` keeps no append-only file, so its server would not load a copy")]
    NotDurable { container: String },
    #[cfg(feature = "docker")]
    #[error("no copy is staged for restore {id}")]
    Unstaged { id: Uuid },
    #[cfg(feature = "docker")]
    #[error("restore {id} stopped while it exchanged the data. Install it again before you discard it")]
    Interrupted { id: Uuid },
    #[cfg(feature = "docker")]
    #[error("the server stopped while it loaded the copy of restore {id}. Its last output was:\n{log}")]
    Unloaded { id: Uuid, log: String, source: Box<DockerError> },
    #[cfg(feature = "docker")]
    #[error(transparent)]
    Docker(Box<DockerError>),
}

impl ValkeyError {
    pub(crate) fn command(command: &'static str) -> impl FnOnce(RedisError) -> Self { move |source| Self::Command { command, user: None, source } }
}

#[cfg(feature = "docker")]
impl From<DockerError> for ValkeyError {
    fn from(source: DockerError) -> Self { Self::Docker(Box::new(source)) }
}
