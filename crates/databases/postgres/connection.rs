use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::time::Instant;
use std::{env, io};

use backon::{Backoff, BackoffBuilder, ExponentialBuilder};
use futures::FutureExt;
use futures::future::BoxFuture;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgArguments, PgConnectOptions, PgSslMode};
use sqlx::query::QueryScalar;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Postgres};
use tokio::time::timeout;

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
    ("role", "none"),
    ("search_path", "public,pg_temp"),
];

pub(crate) const LOCK_TIMEOUT: Duration = Duration::from_secs(3);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Tls<'record> {
    Mode(PgSslMode),
    Verified { authority: &'record str },
}

#[derive(Debug, Clone, Copy)]
pub struct Endpoints<'record> {
    pub host: &'record str = "127.0.0.1",
    pub server: NonZero<u16>,
    pub pooler: Option<NonZero<u16>> = None,
    pub tls: Tls<'record> = Tls::Mode(PgSslMode::Disable),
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
        self.opened(self.options(database)?, run).await
    }

    pub async fn verify_login(self, role: &str, password: &SecretString, database: &str) -> Result<(), PostgresError> { self.opened(self.login(role, password, database)?, async |_| Ok(())).await }

    pub(crate) fn maintaining(self, role: &str, password: &SecretString, (database, lock_timeout): (&str, Duration)) -> Result<PgConnectOptions, PostgresError> {
        let options = self.login(role, password, database)?.options(MAINTENANCE_SETTINGS.iter().copied());
        let lock_timeout = format!("{}ms", milliseconds(lock_timeout));
        Ok(options.options([("default_transaction_isolation", "read committed"), ("lock_timeout", lock_timeout.as_str())]))
    }

    pub(crate) fn login(self, role: &str, password: &SecretString, database: &str) -> Result<PgConnectOptions, PostgresError> {
        let options = PgConnectOptions::new_without_pgpass().host(self.host).port(self.server.get());
        let options = options.username(role).password(password.expose_secret()).database(database).application_name(env!("CARGO_PKG_NAME"));
        let options = match self.tls {
            Tls::Mode(mode) => options.ssl_mode(mode),
            Tls::Verified { authority } => options.ssl_mode(PgSslMode::VerifyFull).ssl_root_cert_from_pem(authority.into()),
        };
        let (options, is_resolved) = match self.host.parse::<IpAddr>() {
            Ok(address) => (options.hostaddr(address), false),
            Err(_) => (options, !self.host.starts_with('/')),
        };
        let inherited = [
            (options.get_options().is_some_and(|held| !held.is_empty()), "has `PGOPTIONS` set, whose settings would reach every administration session"),
            (is_resolved && env::var("PGHOSTADDR").is_ok_and(|held| held.parse::<IpAddr>().is_ok()), "has `PGHOSTADDR` set, which would lead every administration session to that address"),
        ];
        inherited.into_iter().find(|(is_set, _)| *is_set).map_or(Ok(options), |(_, reason)| Err(PostgresError::refused("client", reason)))
    }

    pub(crate) async fn opened<T>(self, options: PgConnectOptions, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let session = async |reached: NonZero<u16>| {
            let options = options.port(reached.get());
            let settled = async {
                let mut connection = connect(&options).await?;
                let outcome = run(&mut connection).await;
                drop(close(connection).await);
                outcome
            };
            settled.await.map_err(|failure: PostgresError| failure.within(options.get_username(), options.get_database().unwrap_or_default()))
        };
        cfg_select! {
            feature = "docker" => match self.container {
                Some(Container { docker, .. }) => docker.with_loopback(self.server, session).await,
                None => session(self.server).await,
            },
            _ => session(self.server).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn connect(options: &PgConnectOptions) -> BoxFuture<'_, Result<PgConnection, sqlx::Error>> {
    let connecting = timeout(CONNECT_TIMEOUT, PgConnection::connect_with(options));
    connecting.map(|opened| opened.unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, format!("no session opened within {CONNECT_TIMEOUT:?}")).into()))).boxed()
}

fn close(connection: PgConnection) -> BoxFuture<'static, Result<(), sqlx::Error>> { connection.close().boxed() }

pub(crate) fn pauses(within: Duration) -> impl Backoff {
    let started = Instant::now();
    let pauses = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_secs(1)).with_jitter().without_max_times().build();
    pauses.map_while(move |pause| Some(pause.min(within.saturating_sub(started.elapsed()))).filter(|pause| !pause.is_zero()))
}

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
