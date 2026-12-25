use core::error::Error;
use core::num::NonZero;
use core::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use tokio::time::{sleep, timeout};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const TRAP: &str = "
CREATE SCHEMA observed;
CREATE UNLOGGED SEQUENCE observed.statements;
CREATE TABLE observed.trap (at bigint);
CREATE FUNCTION observed.spring() RETURNS event_trigger LANGUAGE plpgsql SECURITY DEFINER AS $$
BEGIN
    IF EXISTS (SELECT FROM pg_namespace WHERE nspname ~ '^jobs_[0-9]+$') THEN RETURN; END IF;
    IF nextval('observed.statements') = (SELECT at FROM observed.trap) THEN RAISE EXCEPTION 'cut at %', tg_tag; END IF;
END $$;
CREATE EVENT TRIGGER cut_before ON ddl_command_start EXECUTE FUNCTION observed.spring();
CREATE EVENT TRIGGER cut_after ON ddl_command_end EXECUTE FUNCTION observed.spring();
";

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

pub(crate) async fn until(pool: &PgPool, condition: impl AsRef<str>) -> Result<(), Box<dyn Error>> {
    let holding = async {
        while !sqlx::query_scalar::<_, bool>(AssertSqlSafe(format!("SELECT {}", condition.as_ref()))).fetch_one(pool).await? {
            sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, sqlx::Error>(())
    };
    Ok(timeout(Duration::from_secs(60), holding).await.map_err(|_elapsed| format!("still false: {}", condition.as_ref()))??)
}

pub(super) async fn trapped(pool: &PgPool, at: i64) -> Result<(), sqlx::Error> {
    sqlx::query("WITH cleared AS (DELETE FROM observed.trap) INSERT INTO observed.trap SELECT $1 FROM setval('observed.statements', 1, false)").bind(at).execute(pool).await.map(drop)
}
