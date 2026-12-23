use core::net::Ipv4Addr;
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
    pub server: NonZero<u16>,
    pub pooler: NonZero<u16>,
    pub password: &'record SecretString,
}

impl Endpoints<'_> {
    pub async fn connect(self, database: &str) -> Result<PgConnection, PostgresError> { administer(self.server, self.password, database).await }

    pub async fn with_session<T>(self, database: &str, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        with_session(self.connect(database).await?, ADMINISTRATOR, database, run).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SESSIONS]

pub fn local_options(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> Result<PgConnectOptions, PostgresError> {
    let options = PgConnectOptions::new_without_pgpass().host(&Ipv4Addr::LOCALHOST.to_string()).hostaddr(Ipv4Addr::LOCALHOST).port(port.get());
    let options = options.username(role).password(password.expose_secret()).database(database).ssl_mode(PgSslMode::Disable).application_name(env!("CARGO_PKG_NAME"));
    options.get_options().is_none().then_some(options).ok_or(PostgresError::SessionOptions)
}

pub fn maintenance_options(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> Result<PgConnectOptions, PostgresError> {
    local_options(port, role, password, database).map(|options| options.options(MAINTENANCE_SETTINGS.iter().copied()))
}

pub(crate) async fn administer(port: NonZero<u16>, password: &SecretString, database: &str) -> Result<PgConnection, PostgresError> {
    let options = maintenance_options(port, ADMINISTRATOR, password, database)?.options([("session_preload_libraries", "")]);
    open(&options, ADMINISTRATOR, database).await
}

pub(crate) async fn open(options: &PgConnectOptions, role: &str, database: &str) -> Result<PgConnection, PostgresError> {
    PgConnection::connect_with(options).await.map_err(query_error(role, database))
}

pub(crate) async fn with_session<T>(mut connection: PgConnection, role: &str, database: &str, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
    let outcome = run(&mut connection).await;
    let closed = connection.close().await.map_err(query_error(role, database));
    Validated::from(outcome).map2(Validated::from(closed), |value, ()| value).ok().map_err(PostgresError::independent)
}

// --- [STATEMENTS]

pub(crate) async fn execute_formatted(connection: &mut PgConnection, statement: QueryScalar<'_, Postgres, String, PgArguments>) -> Result<(), sqlx::Error> {
    let written = statement.fetch_one(&mut *connection).await?;
    connection.execute(sqlx::raw_sql(AssertSqlSafe(written))).await.map(drop)
}

pub(crate) async fn existing_databases(connection: &mut PgConnection, names: &[&str]) -> Result<BTreeSet<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT datname::text FROM pg_catalog.pg_database WHERE datname::text = ANY($1)").bind(names).fetch_all(connection).await.map(|rows| rows.into_iter().collect())
}

// --- [FAILURES]

pub(crate) fn login_error(source: &sqlx::Error) -> Option<(&str, Option<&str>)> { source.as_database_error()?.try_downcast_ref::<PgDatabaseError>().map(|error| (error.code(), error.routine())) }

pub(crate) fn query_error(role: &str, database: &str) -> impl Fn(sqlx::Error) -> PostgresError + use<> {
    let (role, database) = (role.to_owned(), database.to_owned());
    move |source| PostgresError::Session { role: role.clone(), database: database.clone(), source: Box::new(source) }
}
