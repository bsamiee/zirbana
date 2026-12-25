use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::io;

use futures::FutureExt;
use futures::future::BoxFuture;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgArguments, PgConnectOptions, PgSslMode};
use sqlx::query::QueryScalar;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Postgres};
use tokio::time::timeout;
use validated::Validated;

#[cfg(feature = "docker")]
use crate::docker::Container;
use crate::errors::PostgresError;
use crate::installation::IDLE_IN_TRANSACTION;

// --- [VALUES] --------------------------------------------------------------------------

pub const ADMINISTRATOR: &str = "postgres";

pub(crate) const MAINTENANCE_SETTINGS: &[(&str, &str)] = &[
    ("statement_timeout", "0"),
    ("lock_timeout", "0"),
    ("transaction_timeout", "0"),
    IDLE_IN_TRANSACTION,
    ("idle_session_timeout", "0"),
    ("client_connection_check_interval", "5s"),
    ("tcp_keepalives_idle", "30"),
    ("tcp_keepalives_interval", "10"),
    ("tcp_keepalives_count", "3"),
    ("default_transaction_read_only", "off"),
    ("local_preload_libraries", ""),
    ("search_path", "public,pg_temp"),
];

pub(crate) const LOCK_TIMEOUT: Duration = Duration::from_secs(3);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Endpoints<'record> {
    pub host: &'record str = "127.0.0.1",
    pub server: NonZero<u16>,
    pub pooler: Option<NonZero<u16>> = None,
    pub ssl_mode: PgSslMode = PgSslMode::Disable,
    pub authority: Option<&'record str> = None,
    pub administrator: &'record str = ADMINISTRATOR,
    pub superuser: bool = true,
    pub password: &'record SecretString,
    pub database: &'record str = ADMINISTRATOR,
    #[cfg(feature = "docker")]
    pub container: Option<Container<'record>> = None,
}

impl Endpoints<'_> {
    pub fn options(self, database: &str) -> Result<PgConnectOptions, PostgresError> {
        let preloaded = self.superuser.then_some(("session_preload_libraries", ""));
        self.maintaining(self.administrator, self.password, (database, LOCK_TIMEOUT)).map(|options| options.options(preloaded))
    }

    pub async fn with_session<T>(self, database: &str, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        self.opened((self.server, self.options(database)?), (self.administrator, database), run).await
    }

    pub async fn verify_login(self, role: &str, password: &SecretString, database: &str) -> Result<(), PostgresError> {
        self.opened((self.server, self.login(role, password, database)?), (role, database), async |_| Ok(())).await
    }

    pub(crate) fn maintaining(self, role: &str, password: &SecretString, (database, lock_timeout): (&str, Duration)) -> Result<PgConnectOptions, PostgresError> {
        let options = self.login(role, password, database)?.options(MAINTENANCE_SETTINGS.iter().copied());
        Ok(options.options([("lock_timeout", format_args!("{}ms", milliseconds(lock_timeout)))]))
    }

    pub(crate) fn login(self, role: &str, password: &SecretString, database: &str) -> Result<PgConnectOptions, PostgresError> {
        let options = PgConnectOptions::new_without_pgpass().host(self.host).port(self.server.get());
        let options = match self.authority {
            Some(authority) => options.ssl_mode(PgSslMode::VerifyFull).ssl_root_cert_from_pem(authority.into()),
            None => options.ssl_mode(self.ssl_mode),
        };
        let options = options.username(role).password(password.expose_secret()).database(database).application_name(env!("CARGO_PKG_NAME"));
        let options = match self.host.parse::<IpAddr>() {
            Ok(address) => options.hostaddr(address),
            Err(_) => options,
        };
        options.get_options().is_none().then_some(options).ok_or_else(|| PostgresError::refused("client", "has `PGOPTIONS` set, whose settings would reach every administration session"))
    }

    pub(crate) async fn opened<T>(
        self,
        (port, options): (NonZero<u16>, PgConnectOptions),
        (role, database): (&str, &str),
        run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>,
    ) -> Result<T, PostgresError> {
        let session = async |reached: NonZero<u16>| {
            let mut connection = connect(options.port(reached.get())).await?;
            let outcome = run(&mut connection).await;
            let closed = close(connection).await.map_err(PostgresError::from);
            Validated::from(outcome).map2(Validated::from(closed), |value, ()| value).ok().map_err(PostgresError::independent)
        };
        #[cfg(feature = "docker")]
        let settled = match self.container {
            Some(Container { docker, .. }) => docker.with_loopback(port, session).await,
            None => session(port).await,
        };
        #[cfg(not(feature = "docker"))]
        let settled = session(port).await;
        settled.map_err(|failure| failure.within(role, database))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn connect(options: PgConnectOptions) -> BoxFuture<'static, Result<PgConnection, sqlx::Error>> {
    async move { timeout(CONNECT_TIMEOUT, PgConnection::connect_with(&options)).await.unwrap_or_else(|elapsed| Err(io::Error::from(elapsed).into())) }.boxed()
}

fn close(connection: PgConnection) -> BoxFuture<'static, Result<(), sqlx::Error>> { connection.close().boxed() }

pub(crate) const fn milliseconds(duration: Duration) -> u128 { duration.as_nanos().div_ceil(Duration::from_millis(1).as_nanos()) }

pub(crate) fn identifier(name: &str) -> String { format!("\"{}\"", name.replace('"', "\"\"")) }

pub(crate) fn literal(text: &str) -> String { format!("'{}'", text.replace('\'', "''")) }

pub(crate) async fn execute(connection: &mut PgConnection, statement: String) -> Result<(), sqlx::Error> { sqlx::raw_sql(AssertSqlSafe(statement)).execute(connection).await.map(drop) }

pub(crate) async fn execute_formatted(connection: &mut PgConnection, statement: QueryScalar<'_, Postgres, String, PgArguments>) -> Result<(), sqlx::Error> {
    match statement.fetch_optional(&mut *connection).await? {
        Some(written) => execute(connection, written).await,
        None => Ok(()),
    }
}
