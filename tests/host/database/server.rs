use core::net::Ipv4Addr;
use core::num::NonZero;
use std::net::TcpListener;

use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{ConnectOptions, Connection, PgConnection};
use zirbana_postgres::errors::Cause;

use super::worker::{Failed, on, stored};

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

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_failure_says_whether_to_wait_to_sign_in_or_to_correct_the_statement() -> Result<(), Failed> {
    on("causes", async |server| {
        stored(server, "cause", async |pool| {
            let options = pool.connect_options();
            let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|listener| listener.local_addr()).map_err(sqlx::Error::from)?.port();
            let stopped = options.as_ref().clone().port(closed).connect().await;
            let stale = options.as_ref().clone().password("stale").connect().await;
            let mut holder = pool.begin().await?;
            sqlx::raw_sql("LOCK TABLE jobs.installation").execute(&mut *holder).await?;
            let mut waiting = pool.acquire().await?;
            let blocked = sqlx::raw_sql("SET lock_timeout = '1ms'; TABLE jobs.installation").execute(&mut *waiting).await;
            let misspelled = sqlx::raw_sql("SELEC 1").execute(&mut *waiting).await;
            let causes = [stopped.err(), stale.err(), blocked.err(), misspelled.err()].map(|failure| failure.as_ref().map(Cause::from));
            assert_eq!(causes, [Cause::Unreachable, Cause::Forbidden, Cause::Busy, Cause::Refused].map(Some));
            Ok(holder.rollback().await?)
        })
        .await
    })
    .await
}
