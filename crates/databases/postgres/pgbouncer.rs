use core::{fmt, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use secrecy::SecretString;
use serde::Serialize;
use serde_json::json;
use sqlx::postgres::{PgRow, PgSslMode};
use sqlx::{PgConnection, Row, SqlSafeStr};
use zirbana_reachability::paths::Transport;

use crate::connection::{Access, Connection};
use crate::errors::PostgresError;
use crate::installation::POOLER;
use crate::roles::connection_limits::ConnectionLimits;
use crate::server::{Server, bounded};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "docker")]
mod pooler;
#[cfg(feature = "docker")]
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OPEN_FILES: u64 = 1 << 16;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LIMITS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserLimits {
    pub pool_size: u64,
    pub connections: u64,
    pub clients: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PoolerLimits {
    pub clients: u64,
    pub users: BTreeMap<String, UserLimits>,
}

impl fmt::Display for PoolerLimits {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "max_client_conn = {}\n\n[users]\n", self.clients)?;
        self.users.iter().filter(|(role, _)| !role.contains('\'')).try_for_each(|(role, UserLimits { pool_size, connections, clients })| {
            writeln!(out, "'{role}' = pool_size={pool_size} max_user_connections={connections} max_user_client_connections={clients}")
        })
    }
}

// --- [SAMPLES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Pool {
    pub database: String,
    pub access: Access,
    pub user: String,
    pub limit: Option<u64>,
    pub active_clients: u64,
    pub waiting_clients: u64,
    pub active_servers: u64,
    pub idle_servers: u64,
    pub starting_servers: u64,
    pub oldest_wait: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PoolerSample {
    #[cfg_attr(feature = "schema", schemars(with = "String", extend("format" = "date-time")))]
    pub time: Timestamp,
    pub pools: Vec<Pool>,
    pub paused: BTreeSet<String>,
}

impl PoolerSample {
    pub async fn observe(console: &Connection<'_>) -> Result<Self, PostgresError> { console.with_console(Self::read).await }

    async fn read(console: &mut PgConnection) -> Result<Self, PostgresError> {
        let users = users(console).await?;
        let databases = listed(console, "SHOW DATABASES", |row| Ok((row.try_get::<String, _>("name")?, count(row, "paused")? > 0))).await?;
        let paused = databases.into_iter().filter(|(_, is_paused)| *is_paused).map(|(name, _)| name).collect();
        let pools = listed(console, "SHOW POOLS", |row| {
            let total = |columns: &[&str]| columns.iter().map(|column| count(row, column)).sum::<Result<u64, _>>();
            let (name, user) = (row.try_get::<&str, _>("database")?, row.try_get::<String, _>("user")?);
            let (database, access) = Access::parse(name);
            let limit = users.get(&user).map(|(limits, _)| limits.pool_size);
            Ok((name != POOLER).then_some(Pool {
                database: database.to_owned(),
                access,
                user,
                limit,
                active_clients: count(row, "cl_active")?,
                waiting_clients: count(row, "cl_waiting")?,
                active_servers: total(&["sv_active", "sv_active_cancel", "sv_being_canceled", "sv_tested"])?,
                idle_servers: total(&["sv_idle", "sv_used"])?,
                starting_servers: count(row, "sv_login")?,
                oldest_wait: Duration::from_secs(count(row, "maxwait")?) + Duration::from_micros(count(row, "maxwait_us")?),
            }))
        });
        let pools = pools.await?.into_iter().flatten().sorted_unstable_by(|left, right| (&left.database, left.access, &left.user).cmp(&(&right.database, right.access, &right.user)));
        Ok(Self { time: Timestamp::now(), pools: pools.collect(), paused })
    }
}

impl fmt::Display for PoolerSample {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.pools.iter().try_for_each(|Pool { database, access, user, active_clients, waiting_clients, active_servers, idle_servers, oldest_wait, .. }| {
            writeln!(
                out,
                "  PgBouncer {}/{user} · {active_clients} active clients, {waiting_clients} waiting, {active_servers} active servers, {idle_servers} idle, oldest wait {:.3}s",
                access.name(database),
                oldest_wait.as_secs_f64()
            )
        })?;
        self.paused.iter().try_for_each(|name| writeln!(out, "  PgBouncer {name} · paused"))
    }
}

// --- [LOGINS]

#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "docker"), expect(dead_code, reason = "Only a PgBouncer in a container takes logins"))]
pub(crate) enum PooledLogin {
    Admitted { principal: String, secret: SecretString },
    Disconnected { replacement: Option<SecretString> },
    Removed,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub(crate) async fn follow(&self, logins: &BTreeMap<String, PooledLogin>, databases: &[&str], limits: Option<&ConnectionLimits<'_>>) -> Result<(), PostgresError> {
        const PENDING: &str = "
            SELECT DISTINCT name::text FROM (
                SELECT datname, shobj_description(oid, 'pg_database') FROM pg_catalog.pg_database WHERE datname::text = ANY($1)
                UNION ALL SELECT datname, shobj_description(usesysid, 'pg_authid') FROM pg_catalog.pg_stat_activity WHERE usename::text = ANY($2) AND datname IS NOT NULL
            ) marks(name, comment) WHERE CASE WHEN comment IS JSON OBJECT THEN (comment::jsonb ->> 'settings_pending')::bool END";
        if logins.is_empty() && databases.is_empty() {
            return self.follow_with_poolers(logins, const { &BTreeSet::new() }, limits).await.map(drop);
        }
        let following = self.with_cluster(self.administrator.database, async |connection| {
            let users = logins.keys().map(String::as_str).collect::<Vec<_>>();
            let pending = sqlx::query_scalar::<_, String>(PENDING).bind(databases).bind(&users).fetch_all(&mut *connection).await?.into_iter().collect::<BTreeSet<_>>();
            let delayed = self.follow_with_poolers(logins, &pending, limits).await?;
            let renewed = pending.difference(&delayed).map(String::as_str).collect::<Vec<_>>();
            let confirmed = if delayed.is_empty() { users } else { Vec::new() };
            Ok(self.mark(connection, &renewed, &confirmed, &json!({ "settings_pending": null })).await?)
        });
        following.await
    }
}

#[cfg(not(feature = "docker"))]
impl Server<'_> {
    pub(crate) async fn narrow_poolers(&self, _: &ConnectionLimits<'_>) -> Result<(), PostgresError> { Ok(()) }

    async fn follow_with_poolers(&self, _: &BTreeMap<String, PooledLogin>, _: &BTreeSet<String>, _: Option<&ConnectionLimits<'_>>) -> Result<BTreeSet<String>, PostgresError> { Ok(BTreeSet::new()) }
}

impl Connection<'_> {
    pub(crate) async fn with_console<T>(&self, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let options = self.options()?.extra_float_digits(None);
        let options = match self.tls {
            Transport::Plain => options.ssl_mode(PgSslMode::Prefer),
            Transport::Tls(_) => options,
        };
        self.with_options(options, run).await
    }
}

pub(crate) async fn answer(console: &mut PgConnection, command: impl SqlSafeStr) -> Result<Vec<PgRow>, sqlx::Error> { bounded(sqlx::raw_sql(command).fetch_all(console)).await }

pub(crate) async fn listed<T>(console: &mut PgConnection, command: &'static str, read: impl Fn(&PgRow) -> Result<T, sqlx::Error>) -> Result<Vec<T>, sqlx::Error> {
    answer(console, command).await?.iter().map(read).collect()
}

pub(crate) fn count(row: &PgRow, column: &str) -> Result<u64, sqlx::Error> {
    u64::try_from(row.try_get_unchecked::<i32, _>(column)?).map_err(|source| sqlx::Error::ColumnDecode { index: column.to_owned(), source: Box::new(source) })
}

async fn users(console: &mut PgConnection) -> Result<BTreeMap<String, (UserLimits, u64)>, sqlx::Error> {
    let users = listed(console, "SHOW USERS", |row| {
        let Some(pool_size) = row.try_get::<Option<&str>, _>("pool_size")?.and_then(|size| size.trim().parse().ok()) else { return Ok(None) };
        let limits = UserLimits { pool_size, connections: count(row, "max_user_connections")?, clients: count(row, "max_user_client_connections")? };
        Ok(Some((row.try_get("name")?, (limits, count(row, "current_connections")?))))
    });
    Ok(users.await?.into_iter().flatten().collect())
}

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "docker")]
pub use self::pooler::Pooler;
#[cfg(feature = "docker")]
pub(crate) use self::pooler::{LOGIN_RETRY, PooledConnection, settle};
#[cfg(feature = "docker")]
pub(crate) use self::routes::Live;
#[cfg(feature = "docker")]
pub use self::routes::{Route, Routes, Traffic};
