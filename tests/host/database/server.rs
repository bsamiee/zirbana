use core::num::NonZero;

use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{Connection, PgConnection};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn options(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> PgConnectOptions {
    PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(port.get()).username(role).password(password.expose_secret()).database(database).ssl_mode(PgSslMode::Disable)
}

pub(crate) async fn login(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> Result<PgConnection, sqlx::Error> {
    PgConnection::connect_with(&options(port, role, password, database)).await
}

pub(crate) fn sqlstate<T>(outcome: Result<T, sqlx::Error>) -> Result<Option<String>, sqlx::Error> {
    match outcome {
        Ok(_) => Ok(None),
        Err(sqlx::Error::Database(answer)) => Ok(answer.code().map(std::borrow::Cow::into_owned)),
        Err(other) => Err(other),
    }
}
