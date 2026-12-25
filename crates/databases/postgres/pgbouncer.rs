use core::error::Error;
use core::fmt;
use core::future::ready;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::TryStreamExt;
use jiff::Timestamp;
use serde::Serialize;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use tokio::time::{Instant, sleep, timeout};

use crate::connection::{Endpoints, execute, identifier};
use crate::errors::PostgresError;
use crate::server::MAX_IDENTIFIER_LENGTH;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const DRAIN: Duration = Duration::from_secs(30);

pub const NAME: &str = "pgbouncer";

pub const PORT: NonZero<u16> = NonZero::new(6432).unwrap();

const POLL: Duration = Duration::from_millis(100);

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

    async fn observe(connection: &mut PgConnection) -> Result<(Self, BTreeSet<String>), PostgresError> {
        let limit = |row: &PgRow| (row.try_get::<&str, _>("key")? == "max_client_conn").then(|| row.try_get::<String, _>("value")).transpose();
        let limits = sqlx::raw_sql("SHOW CONFIG").fetch(&mut *connection).try_filter_map(|row| ready(limit(&row)));
        let clients = pin!(limits).try_next().await?.ok_or_else(|| PostgresError::refused("pooler", "reports no `max_client_conn`"))?;
        let user = |row: &PgRow| {
            let size = row.try_get::<Option<&str>, _>("pool_size")?.map(str::trim).filter(|size| !size.is_empty());
            let limits = size.map(|size| {
                let pool_size = size.parse::<u64>().map_err(|source| undecodable("pool_size", source))?;
                Ok::<_, sqlx::Error>(UserLimits { pool_size, connections: count(row, "max_user_connections")?, clients: count(row, "max_user_client_connections")? })
            });
            Ok::<_, sqlx::Error>((row.try_get::<String, _>("name")?, limits.transpose()?, count(row, "current_client_connections")?))
        };
        let users = sqlx::raw_sql("SHOW USERS").fetch(connection).and_then(|row| ready(user(&row))).try_collect::<Vec<_>>().await?;
        let connected = users.iter().filter(|(.., held)| *held > 0).map(|(role, ..)| role.clone()).collect();
        let users = users.into_iter().filter_map(|(role, limits, _)| Some((role, limits?))).collect();
        Ok((Self { clients: clients.parse::<u64>().map_err(|source| undecodable("value", source))?, users }, connected))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PoolerSample {
    pub time: Timestamp,
    pub pools: Vec<Pool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pool {
    pub database: String,
    pub user: String,
    pub mode: Option<String>,
    pub active_clients: u64,
    pub waiting_clients: u64,
    pub active_servers: u64,
    pub idle_servers: u64,
    pub starting_servers: u64,
    pub oldest_wait: Duration,
}

impl PoolerSample {
    pub async fn observe(connection: &mut PgConnection) -> Result<Self, PostgresError> {
        let mut pools = sqlx::raw_sql("SHOW POOLS").fetch(connection).and_then(|row| ready(Pool::read(&row))).try_collect::<Vec<_>>().await?;
        let time = Timestamp::now();
        pools.sort_unstable_by(|left, right| (&left.database, &left.user).cmp(&(&right.database, &right.user)));
        Ok(Self { time, pools })
    }
}

impl Pool {
    fn read(row: &PgRow) -> Result<Self, sqlx::Error> {
        let total = |columns: &[&str]| columns.iter().map(|column| count(row, column)).sum::<Result<u64, _>>();
        Ok(Self {
            database: row.try_get("database")?,
            user: row.try_get("user")?,
            mode: row.try_get("pool_mode")?,
            active_clients: count(row, "cl_active")?,
            waiting_clients: count(row, "cl_waiting")?,
            active_servers: total(&["sv_active", "sv_active_cancel", "sv_being_canceled", "sv_tested"])?,
            idle_servers: total(&["sv_idle", "sv_used"])?,
            starting_servers: count(row, "sv_login")?,
            oldest_wait: Duration::from_secs(count(row, "maxwait")?) + Duration::from_micros(count(row, "maxwait_us")?),
        })
    }
}

impl fmt::Display for PoolerSample {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.pools.iter().try_for_each(|Pool { database, user, active_clients, waiting_clients, active_servers, idle_servers, oldest_wait, .. }| {
            writeln!(
                out,
                "  PgBouncer {database}/{user} · {active_clients} active clients, {waiting_clients} waiting, {active_servers} active servers, {idle_servers} idle, oldest wait {:.3}s",
                oldest_wait.as_secs_f64()
            )
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Endpoints<'_> {
    pub async fn with_pooler<T>(self, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<Option<T>, PostgresError> {
        let Some(server) = self.pooler else { return Ok(None) };
        let console = Endpoints { server, ..self };
        let options = console.login(self.administrator, self.password, NAME)?.extra_float_digits(None);
        console.opened(options, run).await.map(Some)
    }

    pub(crate) async fn reload_pooler(self, expected: &PoolerLimits) -> Result<(), PostgresError> {
        let reloaded = self.with_pooler(async |connection| {
            execute(connection, "RELOAD".to_owned()).await?;
            let (active, _) = PoolerLimits::observe(connection).await?;
            active.includes(expected).ok_or_else(|| PostgresError::refused("pooler", "still reports different client or server limits after a reload"))
        });
        reloaded.await.map(drop)
    }

    pub async fn reconnect_pooler(self, database: Option<&str>, within: Duration) -> Result<bool, PostgresError> {
        let named = database.map(identifier).filter(|name| name.len() <= MAX_IDENTIFIER_LENGTH).unwrap_or_default();
        let drained = self.with_pooler(async |connection| {
            execute(connection, format!("RECONNECT {named}")).await?;
            let draining = async {
                while is_draining(connection, database).await? {
                    sleep(POLL).await;
                }
                Ok::<_, PostgresError>(())
            };
            timeout(within, draining).await.map_or(Ok(false), |drained| drained.map(|()| true))
        });
        Ok(drained.await?.unwrap_or(true))
    }

    pub async fn retire_sessions(self, processes: &[i32], within: Duration) -> Result<bool, PostgresError> {
        let is_kept = |server: &PgRow| Ok::<_, sqlx::Error>(count(server, "close_needed")? == 0 && processes.contains(&server.try_get("remote_pid")?));
        match self.with_pooler(async |connection| Ok(any_server(connection, is_kept).await?)).await? {
            Some(true) => self.reconnect_pooler(None, within).await,
            _ => Ok(true),
        }
    }

    pub(crate) async fn observe_pooler(self) -> Result<Option<(PoolerLimits, BTreeSet<String>)>, PostgresError> { self.with_pooler(PoolerLimits::observe).await }

    pub(crate) async fn disconnect_clients(self, role: &str) -> Result<(), PostgresError> {
        let disconnected = self.with_pooler(async |connection| {
            let deadline = Instant::now() + DRAIN;
            loop {
                match clients(connection, role).await?.as_slice() {
                    [] => break Ok(()),
                    _ if deadline < Instant::now() => break Err(PostgresError::refused("pooler", format_args!("still accepts clients of `{role}` after disconnecting them for {DRAIN:?}"))),
                    held =>
                        for id in held {
                            match execute(connection, format!("KILL_CLIENT {id}")).await {
                                Err(sqlx::Error::Database(answer)) if answer.message() == "client not found" => {}
                                killed => killed?,
                            }
                        },
                }
            }
        });
        disconnected.await.map(drop)
    }
}

async fn clients(connection: &mut PgConnection, role: &str) -> Result<Vec<i32>, sqlx::Error> {
    let held = |row: &PgRow| (row.try_get::<&str, _>("user")? == role).then(|| row.try_get::<i32, _>("id")).transpose();
    sqlx::raw_sql("SHOW CLIENTS").fetch(connection).try_filter_map(|row| ready(held(&row))).try_collect().await
}

async fn is_draining(connection: &mut PgConnection, database: Option<&str>) -> Result<bool, sqlx::Error> {
    let is_retiring = |server: &PgRow| {
        let held = server.try_get::<&str, _>("database")?;
        Ok::<_, sqlx::Error>(database.is_none_or(|name| name == held) && count(server, "close_needed")? > 0)
    };
    any_server(connection, is_retiring).await
}

async fn any_server(connection: &mut PgConnection, is_sought: impl Fn(&PgRow) -> Result<bool, sqlx::Error>) -> Result<bool, sqlx::Error> {
    sqlx::raw_sql("SHOW SERVERS").fetch(connection).and_then(|server| ready(is_sought(&server))).try_any(ready).await
}

fn count(row: &PgRow, column: &str) -> Result<u64, sqlx::Error> { u64::try_from(row.try_get::<i32, _>(column)?).map_err(|source| undecodable(column, source)) }

fn undecodable(column: &str, source: impl Error + Send + Sync + 'static) -> sqlx::Error { sqlx::Error::ColumnDecode { index: column.to_owned(), source: Box::new(source) } }
