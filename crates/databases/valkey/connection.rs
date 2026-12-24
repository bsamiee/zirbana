use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::io;

use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, Client, ErrorKind, IntoConnectionInfo, RedisConnectionInfo, RedisError};
use secrecy::{ExposeSecret, SecretString};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ADMINISTRATOR: &str = "default";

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

impl ValkeyError {
    pub(crate) fn command(user: &str, command: &'static str) -> impl FnOnce(RedisError) -> Self { move |source| Self::Command { user: user.to_owned(), command, source } }
}

#[derive(Debug, Clone, derive_more::From)]
pub struct Server(pub(crate) MultiplexedConnection);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server {
    pub async fn connect(port: NonZero<u16>, password: &SecretString, timeout: Duration) -> Result<Self, ValkeyError> {
        let opened = async {
            let address = (Ipv4Addr::LOCALHOST.to_string(), port.get()).into_connection_info()?;
            let settings = RedisConnectionInfo::default().set_username(ADMINISTRATOR).set_password(password.expose_secret());
            let client = Client::open(address.set_redis_settings(settings))?;
            client.get_multiplexed_async_connection_with_config(&AsyncConnectionConfig::new().set_connection_timeout(Some(timeout)).set_response_timeout(Some(timeout))).await
        };
        opened.await.map(Self).map_err(|source| match source.kind() {
            ErrorKind::AuthenticationFailed => ValkeyError::command(ADMINISTRATOR, "AUTH")(source),
            _ => ValkeyError::Connection { port, source },
        })
    }
}
