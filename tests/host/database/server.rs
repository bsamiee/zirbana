use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use tokio::time::{sleep, timeout};
use zirbana_postgres::PostgresError;

use crate::support::shared::Shared;

// --- [VALUES] --------------------------------------------------------------------------

const CUTS: &str = "
CREATE SCHEMA observed;
CREATE TABLE observed.cut (at text);
CREATE TABLE observed.standing AS SELECT oid, nspname FROM pg_namespace;
CREATE FUNCTION observed.spring() RETURNS event_trigger LANGUAGE plpgsql SECURITY DEFINER AS $$
DECLARE reached text;
BEGIN
    IF EXISTS (SELECT FROM observed.standing former JOIN pg_namespace held USING (oid) WHERE held.nspname <> former.nspname) THEN RETURN; END IF;
    PERFORM set_config('observed.met', (coalesce(nullif(current_setting('observed.met', true), ''), '0')::int + 1)::text, true);
    reached := concat_ws(' ', tg_event, current_setting('observed.met'), current_query());
    IF reached NOT IN (SELECT at FROM observed.cut) THEN RAISE EXCEPTION '%', reached; END IF;
END $$;
REVOKE EXECUTE ON FUNCTION observed.spring() FROM PUBLIC;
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

pub(crate) async fn cut_at_each_statement<T>(
    pool: &PgPool,
    change: impl AsyncFn() -> Result<T, PostgresError>,
    stands: &impl AsyncFn(&str) -> Result<(), Box<dyn Error>>,
) -> Result<T, Box<dyn Error>> {
    sqlx::raw_sql(CUTS).execute(pool).await?;
    let mut cuts = 0;
    loop {
        let failure = match change().await {
            Ok(changed) => {
                assert_ne!(cuts, 0, "the change runs no DDL statement");
                sqlx::raw_sql("DROP EVENT TRIGGER cut_before; DROP EVENT TRIGGER cut_after").execute(pool).await?;
                return Ok(changed);
            }
            Err(failure) => failure,
        };
        let answer = failure.query().and_then(sqlx::Error::as_database_error).filter(|answer| answer.code().as_deref() == Some("P0001"));
        let Some(cut) = answer.map(|answer| answer.message().to_owned()) else { return Err(failure.into()) };
        sqlx::query("INSERT INTO observed.cut VALUES ($1)").bind(&cut).execute(pool).await?;
        stands(&cut).await?;
        cuts += 1;
    }
}

pub(crate) async fn described(server: &Shared, database: &str, schemas: &str) -> Result<BTreeSet<String>, Box<dyn Error>> {
    let dump = server.dump(database, schemas).await?.replace(database, "declared");
    Ok(dump.lines().filter(|line| !line.starts_with("COMMENT ON SCHEMA")).map(|line| line.trim_end_matches(',').to_owned()).collect())
}
