use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::TryStreamExt;
use jiff::Timestamp;
use serde::Serialize;
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, PgConnection, Row, TypeInfo, ValueRef};
use tokio::time::timeout;

use crate::connection::{ADMINISTRATOR, Endpoints};
use crate::errors::PostgresError;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const DRAIN: Duration = Duration::from_secs(30);

pub const NAME: &str = "pgbouncer";

pub const PORT: NonZero<u16> = NonZero::new(6432).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PoolerLimits {
    pub clients: u64,
    pub users: BTreeMap<String, UserLimits>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserLimits {
    pub pool_size: u64,
    pub connections: u64,
    pub clients: u64,
}

impl fmt::Display for PoolerLimits {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "max_client_conn = {}\n\n[users]\n", self.clients)?;
        self.users.iter().try_for_each(|(role, UserLimits { pool_size, connections, clients })| {
            writeln!(out, "{role} = pool_size={pool_size} max_user_connections={connections} max_user_client_connections={clients}")
        })
    }
}

impl PoolerLimits {
    pub(crate) fn includes(&self, wanted: &Self) -> bool { self.clients == wanted.clients && wanted.users.iter().all(|(role, limits)| self.users.get(role) == Some(limits)) }

    pub(crate) async fn observe(connection: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let settings =
            sqlx::raw_sql("SHOW CONFIG").fetch(&mut *connection).and_then(async |row| Ok((row.try_get("key")?, row.try_get("value")?))).try_collect::<BTreeMap<String, Option<String>>>().await?;
        let clients =
            settings.get("max_client_conn").and_then(Option::as_deref).ok_or_else(|| sqlx::Error::protocol("PgBouncer did not report max_client_conn"))?.parse().map_err(sqlx::Error::protocol)?;
        let users = sqlx::raw_sql("SHOW USERS").fetch(connection).try_filter_map(async |row| {
            let count = |column| u64::try_from(row.try_get::<i32, _>(column)?).map_err(sqlx::Error::protocol);
            let limits = |size: &str| {
                let pool_size = size.parse().map_err(sqlx::Error::protocol)?;
                Ok::<_, sqlx::Error>((row.try_get("name")?, UserLimits { pool_size, connections: count("max_user_connections")?, clients: count("max_user_client_connections")? }))
            };
            row.try_get::<Option<&str>, _>("pool_size")?.map(str::trim).filter(|size| !size.is_empty()).map(limits).transpose()
        });
        Ok(Self { clients, users: users.try_collect().await? })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PoolerSample {
    pub time: Timestamp,
    #[serde(rename = "pools")]
    pub(crate) entries: Vec<Pool>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Pool {
    pub(crate) database: String,
    pub(crate) user: String,
    pub(crate) mode: Option<String>,
    pub(crate) clients: [u64; 2],
    pub(crate) servers: [u64; 4],
    pub(crate) oldest_wait: Duration,
}

impl PoolerSample {
    pub async fn observe(connection: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let mut pools: Vec<_> = sqlx::raw_sql("SHOW POOLS").fetch(connection).and_then(|row| core::future::ready(Pool::read(&row))).try_collect().await?;
        let time = Timestamp::now();
        pools.sort_unstable_by(|left, right| (&left.database, &left.user).cmp(&(&right.database, &right.user)));
        Ok(Self { time, entries: pools })
    }
}

impl Pool {
    fn read(row: &PgRow) -> Result<Self, sqlx::Error> {
        let count = |column: &str| {
            let signed = match row.try_get_raw(column)?.type_info().name() {
                "INT4" => row.try_get::<i32, _>(column).map(i64::from)?,
                _ => row.try_get::<i64, _>(column)?,
            };
            u64::try_from(signed).map_err(|error| sqlx::Error::ColumnDecode { index: column.to_owned(), source: Box::new(error) })
        };
        Ok(Self {
            database: row.try_get("database")?,
            user: row.try_get("user")?,
            mode: row.try_get("pool_mode")?,
            clients: [count("cl_active")?, count("cl_waiting")?],
            servers: [count("sv_active")?, count("sv_idle")?, count("sv_used")?, count("sv_login")?],
            oldest_wait: Duration::from_secs(count("maxwait")?).saturating_add(Duration::from_micros(count("maxwait_us")?)),
        })
    }
}

impl fmt::Display for PoolerSample {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.entries.iter().try_for_each(|pool| {
            let [active, waiting] = pool.clients;
            let [serving, idle, _, _] = pool.servers;
            writeln!(
                out,
                "  PgBouncer {}/{} · {active} active clients, {waiting} waiting, {serving} active servers, {idle} idle, oldest wait {:.3}s",
                pool.database,
                pool.user,
                pool.oldest_wait.as_secs_f64()
            )
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Endpoints<'_> {
    pub async fn with_pooler<T>(self, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, sqlx::Error>) -> Result<Option<T>, PostgresError> {
        let Some(port) = self.pooler else { return Ok(None) };
        let options = self.login(ADMINISTRATOR, self.password, NAME)?.extra_float_digits(None).statement_cache_capacity(0);
        self.opened((port, options), (ADMINISTRATOR, NAME), async |connection| Ok(run(connection).await?)).await.map(Some)
    }

    pub(crate) async fn reload_pooler(self, expected: &PoolerLimits) -> Result<(), PostgresError> {
        let active = self.with_pooler(async |connection| {
            sqlx::raw_sql("RELOAD").execute(&mut *connection).await?;
            PoolerLimits::observe(connection).await
        });
        active.await?.is_none_or(|active| active.includes(expected)).ok_or_else(|| PostgresError::refused("pooler", "still reports different client or server limits after a reload"))
    }

    pub async fn reconnect_pooler(self, database: Option<&str>, within: Duration) -> Result<bool, PostgresError> {
        let database = database.map_or_else(String::new, |name| format!(" \"{}\"", name.replace('"', "\"\"")));
        let drained = self.with_pooler(async |connection| {
            sqlx::raw_sql(AssertSqlSafe(format!("RECONNECT{database}"))).execute(&mut *connection).await?;
            timeout(within, sqlx::raw_sql(AssertSqlSafe(format!("WAIT_CLOSE{database}"))).execute(connection)).await.map_or(Ok(false), |drained| drained.map(|_| true))
        });
        Ok(drained.await?.unwrap_or(true))
    }

    pub(crate) async fn observe_pooler(self) -> Result<Option<(PoolerLimits, BTreeSet<String>)>, PostgresError> {
        self.with_pooler(async |connection| Ok((PoolerLimits::observe(&mut *connection).await?, clients(connection).await?.into_iter().map(|(role, _)| role).collect()))).await
    }

    pub(crate) async fn disconnect_clients(self, role: &str) -> Result<(), PostgresError> {
        let disconnected = self.with_pooler(async |connection| {
            for (_, id) in clients(connection).await?.into_iter().filter(|(user, _)| user == role) {
                match sqlx::raw_sql(AssertSqlSafe(format!("KILL_CLIENT {id}"))).execute(&mut *connection).await {
                    Err(sqlx::Error::Database(answer)) if answer.message() == "client not found" => {}
                    outcome => outcome.map(drop)?,
                }
            }
            let remains = clients(connection).await?.into_iter().any(|(user, _)| user == role);
            (!remains).ok_or_else(|| sqlx::Error::protocol(format!("PgBouncer still holds clients of `{role}` after disconnecting them")))
        });
        disconnected.await.map(drop)
    }
}

async fn clients(connection: &mut PgConnection) -> Result<Vec<(String, i32)>, sqlx::Error> {
    sqlx::raw_sql("SHOW CLIENTS").fetch(connection).and_then(async |row| Ok((row.try_get("user")?, row.try_get("id")?))).try_collect().await
}
