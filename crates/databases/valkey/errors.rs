use core::num::NonZero;
use std::io;

use redis::RedisError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum ValkeyError {
    #[error("connection to port {port} failed")]
    Connection { port: NonZero<u16>, source: RedisError },
    #[error("`{command}` of user `{user}` failed")]
    Command { user: String, command: &'static str, source: RedisError },
    #[error("could not copy the server's dataset")]
    Snapshot { source: io::Error },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn command_error(user: &str, command: &'static str) -> impl FnOnce(RedisError) -> ValkeyError { move |source| ValkeyError::Command { user: user.to_owned(), command, source } }
