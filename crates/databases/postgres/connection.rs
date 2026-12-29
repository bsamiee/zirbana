use core::{net::IpAddr, num::NonZero, time::Duration};
use std::{env, io};

use backon::{Backoff, BackoffBuilder, ExponentialBuilder};
use futures::{FutureExt, future::BoxFuture};
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgArguments, PgConnectOptions, PgSslMode};
use sqlx::{AssertSqlSafe, Connection, PgConnection, Postgres, query::QueryScalar};
use tokio::time::{Instant, timeout};

#[cfg(feature = "docker")]
use crate::docker::Container;
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, IDLE_IN_TRANSACTION, LOCK_TIMEOUT};

// --- [VALUES] --------------------------------------------------------------------------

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
    #[cfg(feature = "docker")]
    pub former_administrator: Option<(&'record str, &'record SecretString)> = None,
    pub database: &'record str = ADMINISTRATOR,
    #[cfg(feature = "docker")]
    pub container: Option<Container<'record>> = None,
}

#[derive(Debug, Clone, Copy)]
pub struct Server<'server> {
    pub endpoints: Endpoints<'server>,
    pub owner: &'server str,
    pub reserved_schemas: &'server [&'server str] = &[],
    pub system: Option<u64> = None,
    pub concurrency: NonZero<usize>,
    pub drain: Duration = Duration::from_secs(30),
}

impl Server<'_> {
    pub(crate) async fn cluster(&self, connection: &mut PgConnection, target: Option<u64>) -> Result<u64, PostgresError> {
        let found = sqlx::query_scalar::<_, i64>("SELECT (pg_catalog.pg_control_system()).system_identifier").fetch_one(connection).await?.cast_unsigned();
        match self.system.into_iter().chain(target).find(|&expected| expected != found) {
            Some(expected) => Err(PostgresError::ClusterMismatch { expected, found }),
            None => Ok(found),
        }
    }

    pub async fn with_cluster<T>(&self, database: &str, target: Option<u64>, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let session = async |connection: &mut PgConnection| {
            if self.system.is_some() || target.is_some() {
                self.cluster(connection, target).await?;
            }
            run(connection).await
        };
        self.endpoints.with_session(database, session).await
    }
}

impl Endpoints<'_> {
    pub fn options(self, database: &str) -> Result<PgConnectOptions, PostgresError> {
        let preloaded = self.superuser.then_some(("session_preload_libraries", ""));
        let options = self.maintaining(self.administrator, self.password, (database, LOCK_TIMEOUT))?.options(preloaded);
        #[cfg(feature = "docker")]
        let options = options.options((self.superuser && self.container.is_some() && self.administrator != ADMINISTRATOR).then_some(("role", ADMINISTRATOR)));
        Ok(options)
    }

    pub async fn with_session<T>(self, database: &str, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        self.opened(self.options(database)?, run).await
    }

    pub async fn verify_login(self, role: &str, password: &SecretString, database: &str) -> Result<(), PostgresError> { self.opened(self.login(role, password, database)?, async |_| Ok(())).await }

    pub(crate) fn maintaining(self, role: &str, password: &SecretString, (database, lock_timeout): (&str, Duration)) -> Result<PgConnectOptions, PostgresError> {
        let bounds = [("default_transaction_isolation", "read committed".to_owned()), ("lock_timeout", format!("{}ms", milliseconds(lock_timeout)))];
        Ok(self.login(role, password, database)?.options(MAINTENANCE_SETTINGS.iter().copied()).options(bounds))
    }

    pub(crate) fn login(self, role: &str, password: &SecretString, database: &str) -> Result<PgConnectOptions, PostgresError> {
        let options = PgConnectOptions::new_without_pgpass().host(self.host).port(self.server.get());
        let options = options.username(role).password(password.expose_secret()).database(database).application_name(env!("CARGO_PKG_NAME"));
        let address = self.host.parse::<IpAddr>().ok();
        let options = match self.tls {
            Tls::Mode(mode) => options.ssl_mode(mode),
            Tls::Verified { authority } => options.ssl_mode(if address.is_some() { PgSslMode::VerifyCa } else { PgSslMode::VerifyFull }).ssl_root_cert_from_pem(authority.into()),
        };
        let is_diverted = address.is_none() && !self.host.starts_with('/') && env::var("PGHOSTADDR").is_ok_and(|held| held.parse::<IpAddr>().is_ok());
        let options = match address {
            Some(address) => options.hostaddr(address),
            None => options,
        };
        match options.get_options() {
            Some(held) if !held.is_empty() => Err(PostgresError::refused("client", "has `PGOPTIONS` set, whose settings would reach every administration session")),
            _ if is_diverted => Err(PostgresError::refused("client", "has `PGHOSTADDR` set, which would lead every administration session to that address")),
            _ => Ok(options),
        }
    }

    pub(crate) async fn opened<T>(self, options: PgConnectOptions, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let session = async |reached: NonZero<u16>| {
            let options = options.port(reached.get());
            let settled = async {
                let mut connection = connect(&options).await?;
                let outcome = run(&mut connection).await;
                drop(connection.close().boxed().await);
                outcome
            };
            settled.await.map_err(|failure: PostgresError| failure.with_session_context(options.get_username(), options.get_database().unwrap_or_default()))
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
