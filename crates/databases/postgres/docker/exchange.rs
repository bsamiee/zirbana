use core::{pin::pin, time::Duration};

use itertools::Itertools;
use nonempty_collections::nev;
use sqlx::{Connection, PgConnection, postgres::types::Oid};
use tokio::time::sleep;

use super::Instance;
use crate::errors::PostgresError;
use crate::server::{execute, identifier, poll};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Instance<'_> {
    pub(super) async fn close_database(&self, connection: &mut PgConnection, (database, oid): (&str, u32)) -> Result<(), PostgresError> {
        const END_SESSIONS: &str = "WITH sessions AS (SELECT pid, pg_terminate_backend(pid) FROM pg_stat_activity WHERE datid = $1 AND backend_type = 'client backend')
            SELECT string_agg(pid::text, ', ') FROM sessions";
        limit_connections(&mut *connection, (database, oid), 0).await?;
        let ending = poll(self.drain, async || {
            let sessions = sqlx::query_scalar::<_, Option<String>>(END_SESSIONS).bind(Oid(oid)).fetch_one(&mut *connection).await?;
            Ok(sessions.map_or(Ok(()), Err))
        });
        ending.await?.map_err(|sessions| PostgresError::refused(database, format_args!("has sessions still writing: {}", sessions.unwrap_or_default())))
    }

    pub(super) async fn rename(&self, connection: &mut PgConnection, databases: &[&str], statement: String) -> Result<(), PostgresError> {
        let lookup = sqlx::query_as::<_, (i64, Vec<Oid>, Vec<String>)>(
            "SELECT (pg_control_system()).system_identifier, array_agg(oid ORDER BY oid), array_agg(datname::text ORDER BY oid) FROM pg_database WHERE datname = ANY($1)",
        );
        let (system, oids, names) = lookup.bind(databases).fetch_one(&mut *connection).await?;
        let renaming = async |session: &mut PgConnection| {
            self.cluster(&mut *session, Some(system.cast_unsigned())).await?;
            let ending = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
                WHERE (datid, datname::text) IN (SELECT * FROM unnest($1::oid[], $2::text[])) AND backend_type IS DISTINCT FROM 'autovacuum worker'";
            let vacating = async {
                loop {
                    match sqlx::query(ending).bind(&oids).bind(&names).execute(&mut *session).await {
                        Ok(_) => sleep(Duration::from_millis(50)).await,
                        Err(stopped) => break PostgresError::from(stopped),
                    }
                }
            };
            let mut renamed = pin!(execute(connection, statement));
            tokio::select! {
                biased;
                outcome = &mut renamed => Ok(outcome?),
                stopped = vacating => renamed.await.map_err(|refused| PostgresError::independent(nev![refused.into(), stopped])),
            }
        };
        self.with_cluster(self.administrator.database, renaming).await
    }
}

pub(super) async fn identified(connection: &mut PgConnection, (database, oid): (&str, u32)) -> Result<(), PostgresError> {
    let observed = sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1 AND oid = $2)");
    let is_same = observed.bind(database).bind(Oid(oid)).fetch_one(connection).await?;
    is_same.ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), format_args!("is no longer the one with OID {oid}")))
}

pub(super) async fn limit_connections(connection: &mut PgConnection, (database, oid): (&str, u32), limit: i32) -> Result<(), PostgresError> {
    let mut change = connection.begin().await?;
    execute(&mut change, format!("ALTER DATABASE {} CONNECTION LIMIT {limit}", identifier(database))).await?;
    identified(&mut change, (database, oid)).await?;
    Ok(change.commit().await?)
}

pub(super) async fn require_detached(connection: &mut PgConnection, database: &str) -> Result<(), PostgresError> {
    let attached = sqlx::query_scalar::<_, String>(
        "SELECT 'replication slot ' || slot_name FROM pg_replication_slots WHERE database = $1
         UNION ALL SELECT 'prepared transaction ' || gid FROM pg_prepared_xacts WHERE database = $1
         UNION ALL SELECT 'subscription ' || subname FROM pg_subscription WHERE subdbid = (SELECT oid FROM pg_database WHERE datname = $1) ORDER BY 1",
    );
    let attached = attached.bind(database).fetch_all(connection).await?;
    attached
        .is_empty()
        .ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), format_args!("still has {}, which would stay with the retired database", attached.iter().format(", "))))
}

pub(super) async fn drop_database(connection: &mut PgConnection, database: &str) -> Result<(), PostgresError> {
    Ok(execute(connection, format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", identifier(database))).await?)
}
