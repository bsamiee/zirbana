use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgArguments, PgConnectOptions, PgDatabaseError, PgSslMode};
use sqlx::query::QueryScalar;
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection, Postgres};
use validated::Validated;

use crate::errors::PostgresError;

// --- [VALUES] --------------------------------------------------------------------------

pub const ADMINISTRATOR: &str = "postgres";

pub const MAINTENANCE_SETTINGS: &[(&str, &str)] = &[
    ("statement_timeout", "0"),
    ("lock_timeout", "0"),
    ("transaction_timeout", "0"),
    ("idle_in_transaction_session_timeout", "0"),
    ("idle_session_timeout", "0"),
    ("default_transaction_read_only", "off"),
    ("local_preload_libraries", ""),
    ("search_path", "public,pg_temp"),
];

pub(crate) const LOCK_TIMEOUT: Duration = Duration::from_secs(3);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Endpoints<'record> {
    pub host: &'record str = "127.0.0.1",
    pub server: NonZero<u16>,
    pub pooler: Option<NonZero<u16>> = None,
    pub ssl_mode: PgSslMode = PgSslMode::Disable,
    pub administrator: &'record str = ADMINISTRATOR,
    pub superuser: bool = true,
    pub password: &'record SecretString,
    pub database: &'record str = ADMINISTRATOR,
}

impl Endpoints<'_> {
    pub fn options(self, database: &str) -> Result<PgConnectOptions, PostgresError> {
        let preloaded = self.superuser.then_some(("session_preload_libraries", ""));
        self.login(self.administrator, self.password, database).map(|options| options.options(MAINTENANCE_SETTINGS.iter().copied().chain(preloaded)))
    }

    pub async fn connect(self, database: &str) -> Result<PgConnection, PostgresError> {
        PgConnection::connect_with(&self.options(database)?).await.map_err(|source| PostgresError::from(source).within(self.administrator, database))
    }

    pub async fn with_session<T>(self, database: &str, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let mut connection = self.connect(database).await?;
        let outcome = run(&mut connection).await;
        let closed = connection.close().await.map_err(PostgresError::from);
        let settled = Validated::from(outcome).map2(Validated::from(closed), |value, ()| value).ok();
        settled.map_err(|failures| PostgresError::independent(failures).within(self.administrator, database))
    }

    pub async fn verify_login(self, role: &str, password: &SecretString, database: &str) -> Result<(), PostgresError> {
        let opened = async { PgConnection::connect_with(&self.login(role, password, database)?).await?.close().await.map_err(PostgresError::from) };
        opened.await.map_err(|failure| failure.within(role, database))
    }

    pub(crate) fn login(self, role: &str, password: &SecretString, database: &str) -> Result<PgConnectOptions, PostgresError> {
        let options = PgConnectOptions::new_without_pgpass().host(self.host).port(self.server.get()).ssl_mode(self.ssl_mode);
        let options = options.username(role).password(password.expose_secret()).database(database).application_name(env!("CARGO_PKG_NAME"));
        let options = match self.host.parse::<IpAddr>() {
            Ok(address) => options.hostaddr(address),
            Err(_) => options,
        };
        options.get_options().is_none().then_some(options).ok_or(PostgresError::SessionOptions)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn execute_formatted(connection: &mut PgConnection, statement: QueryScalar<'_, Postgres, String, PgArguments>) -> Result<(), sqlx::Error> {
    match statement.fetch_optional(&mut *connection).await? {
        Some(written) => connection.execute(sqlx::raw_sql(AssertSqlSafe(written))).await.map(drop),
        None => Ok(()),
    }
}

pub(crate) async fn existing_databases(connection: &mut PgConnection, names: &[&str]) -> Result<BTreeSet<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT datname::text FROM pg_catalog.pg_database WHERE datname::text = ANY($1)").bind(names).fetch_all(connection).await.map(|rows| rows.into_iter().collect())
}

pub(crate) fn login_error(source: &sqlx::Error) -> Option<(&str, Option<&str>)> { source.as_database_error()?.try_downcast_ref::<PgDatabaseError>().map(|error| (error.code(), error.routine())) }
