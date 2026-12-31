use core::{fmt, net::SocketAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use sqlx::{AssertSqlSafe, PgConnection, Row, SqlSafeStr, postgres::PgRow};

use crate::connection::{Access, Connection};
use crate::errors::{Cause, PostgresError};
use crate::installation::{MAX_IDENTIFIER_LENGTH, POOLER};
use crate::roles::{PooledLogin, PoolerChanges};
#[cfg(not(feature = "docker"))]
use crate::server::with_connection;
use crate::server::{Server, bounded, identifier, poll};
#[cfg(feature = "docker")]
use crate::{docker::Container, server::with_container_connection};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "docker")]
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OPEN_FILES: u64 = 1 << 16;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LIMITS]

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

impl UserLimits {
    pub(crate) fn narrowed(self, active: Self) -> Self {
        Self { pool_size: self.pool_size.min(active.pool_size), connections: self.connections.min(active.connections), clients: self.clients.min(active.clients) }
    }
}

impl PoolerLimits {
    pub(crate) fn narrowed(&self, next: &Self) -> Self {
        let users = self.users.iter().map(|(user, active)| (user.clone(), next.users.get(user).map_or(*active, |limits| limits.narrowed(*active))));
        Self { clients: self.clients.min(next.clients), users: users.collect() }
    }

    pub(crate) fn file(&self, live: &Self) -> String {
        let retired = live.users.keys().filter(|user| !self.users.contains_key(*user));
        format!("{self}{}", retired.format_with("", |user, write| write(&format_args!("'{user}' = pool_size=-1\n"))))
    }

    pub(crate) fn with(mut self, user: &str, limits: Option<UserLimits>) -> Self {
        self.users.remove(user);
        self.users.extend(limits.map(|limits| (user.to_owned(), limits)));
        self
    }

    pub(crate) async fn observe(connection: &mut PgConnection) -> Result<Self, PostgresError> {
        let settings = listed(connection, "SHOW CONFIG", |row| Ok((row.try_get::<String, _>("key")?, row.try_get::<Option<String>, _>("value")?))).await?;
        let clients = settings.into_iter().find(|(key, _)| key == "max_client_conn").and_then(|(_, value)| value?.parse().ok());
        let clients = clients.ok_or_else(|| PostgresError::refused("pooler", "reports no `max_client_conn`"))?;
        Ok(Self { clients, users: users(connection).await? })
    }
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
pub struct PoolerSample {
    #[cfg_attr(feature = "schema", schemars(with = "String", extend("format" = "date-time")))]
    pub time: Timestamp,
    pub pools: Vec<Pool>,
    pub paused: BTreeSet<String>,
}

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

impl PoolerSample {
    pub async fn observe(connection: &mut PgConnection) -> Result<Self, PostgresError> {
        let limits = users(connection).await?;
        let databases = listed(connection, "SHOW DATABASES", |row| Ok((row.try_get::<String, _>("name")?, count(row, "paused")? > 0))).await?;
        let paused = databases.into_iter().filter(|(_, is_paused)| *is_paused).map(|(name, _)| name).collect();
        let pools = listed(connection, "SHOW POOLS", |row| {
            let total = |columns: &[&str]| columns.iter().map(|column| count(row, column)).sum::<Result<u64, _>>();
            let (name, user) = (row.try_get::<&str, _>("database")?, row.try_get::<String, _>("user")?);
            let (database, access) = Access::parse(name);
            let limit = limits.get(&user).map(|limits| limits.pool_size);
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

#[derive(Debug, Clone, Copy)]
pub struct Pooler<'pooler> {
    pub console: Connection<'pooler>,
    #[cfg(feature = "docker")]
    pub container: Option<Container<'pooler>> = None,
}

struct PooledClient {
    id: u32,
    user: String,
    database: String,
    is_signing_in: bool,
}

pub(crate) struct PooledConnection {
    pub(crate) database: String,
    process: i32,
    pub(crate) is_retired: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'server> Server<'server> {
    pub fn pooler(&self) -> Option<Pooler<'server>> {
        let port = self.hosting.pooler()?;
        let address = self.administrator.address.map(|address| SocketAddr::new(address.ip(), port.get()));
        let console = Connection { address, port, database: POOLER, ..self.administrator };
        Some(Pooler {
            console,
            #[cfg(feature = "docker")]
            container: self.container,
        })
    }
}

impl Pooler<'_> {
    pub async fn with_console<T>(&self, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let options = self.console.options()?.extra_float_digits(None);
        cfg_select! {
            feature = "docker" => with_container_connection(self.container, &options, run).await,
            _ => with_connection(&options, run).await,
        }
    }

    pub async fn sample(&self) -> Result<PoolerSample, PostgresError> { self.with_console(PoolerSample::observe).await }

    pub(crate) async fn settles(&self, within: Duration, is_settled: impl AsyncFn(&mut PgConnection) -> Result<bool, PostgresError>) -> Result<bool, PostgresError> {
        let polling = poll(within, async || match self.with_console(&is_settled).await {
            Err(lost) if lost.query().map(Cause::from) == Some(Cause::Unreachable) => Ok(Err(Some(lost))),
            observed => Ok(observed?.ok_or(None)),
        });
        match polling.await? {
            Ok(()) => Ok(true),
            Err(Some(Some(lost))) => Err(lost),
            Err(Some(None) | None) => Ok(false),
        }
    }

    // --- [CHANGES]

    pub(crate) async fn change_limits(&self, logins: &BTreeMap<String, PooledLogin>, change: impl Fn(PoolerLimits) -> PoolerLimits) -> Result<PoolerLimits, PostgresError> {
        let is_due = |limits: &PoolerLimits, live: &PoolerLimits| limits != live || !logins.is_empty() || self.console.user == POOLER;
        let changing = async |console: &mut PgConnection| {
            let live = PoolerLimits::observe(console).await?;
            let limits = change(live.clone());
            if is_due(&limits, &live) {
                self.write(console, limits.file(&live), logins, &limits).await?;
            }
            Ok::<_, PostgresError>(limits)
        };
        let live = self.with_console(PoolerLimits::observe).await?;
        let limits = match Some(change(live.clone())).filter(|limits| !is_due(limits, &live)) {
            Some(limits) => limits,
            None => cfg_select! {
                feature = "docker" => self.exclusively(async || self.with_console(changing).await).await?,
                _ => self.with_console(changing).await?,
            },
        };
        let unlimited = limits.users.keys().filter(|user| user.contains('\''));
        PostgresError::unless("pooler", unlimited.map(|user| format!("cannot limit `{user}`, as its files hold no name with a quote")))?;
        Ok(limits)
    }

    #[cfg(not(feature = "docker"))]
    async fn write(&self, _: &mut PgConnection, limits: String, _: &BTreeMap<String, PooledLogin>, _: &PoolerLimits) -> Result<(), PostgresError> {
        Err(PostgresError::refused("pooler", format_args!("reads these limits from a file, which the feature `docker` alone writes:\n{limits}")))
    }

    pub async fn follow(&self, changes: &PoolerChanges, within: Duration) -> Result<BTreeSet<String>, PostgresError> {
        self.change_limits(&changes.logins, |live| changes.limits(live)).await?;
        let ended = changes.logins.iter().filter(|(_, login)| login.ends_sessions()).map(|(user, _)| user.clone());
        self.disconnect(&ended.collect(), within).await?;
        self.renew(&changes.databases, within).await
    }

    pub async fn follow_all(poolers: &[Self], server: &Server<'_>, changes: PoolerChanges, within: Duration) -> Result<BTreeSet<String>, PostgresError> {
        let following = join_all(poolers.iter().map(|pooler| pooler.follow(&changes, within))).await;
        let (delayed, refused): (Vec<_>, Vec<_>) = following.into_iter().partition_result();
        PostgresError::all(refused)?;
        let delayed = itertools::concat(delayed);
        let logins = if delayed.is_empty() { changes.logins } else { BTreeMap::new() };
        server.confirm_renewal(PoolerChanges { databases: &changes.databases - &delayed, logins }).await?;
        Ok(delayed)
    }

    // --- [SESSIONS]

    pub(crate) async fn disconnect(&self, logins: &BTreeSet<String>, within: Duration) -> Result<(), PostgresError> {
        if logins.is_empty() {
            return Ok(());
        }
        let latest = self.with_console(async |console| Ok(clients(console).await?.into_iter().filter(|client| client.database == POOLER).map(|client| client.id).max().unwrap_or(u32::MAX))).await?;
        let is_former = |client: &PooledClient| client.id < latest && client.database != "(nodb)" && (logins.contains(&client.user) || client.is_signing_in && client.user == "(nouser)");
        let is_clear = self.settles(within, async |console| {
            let leaving = clients(console).await?.into_iter().filter(is_former).collect::<Vec<_>>();
            for client in leaving.iter().filter(|client| !client.is_signing_in) {
                unless_absent(console, format!("KILL_CLIENT {}", client.id), "client not found").await?;
            }
            Ok(leaving.is_empty())
        });
        is_clear.await?.ok_or_else(|| PostgresError::refused("pooler", format_args!("still has clients of {} after disconnecting them for {within:?}", logins.iter().format(", "))))
    }

    async fn renew(&self, databases: &BTreeSet<String>, within: Duration) -> Result<BTreeSet<String>, PostgresError> {
        if databases.is_empty() {
            return Ok(BTreeSet::new());
        }
        let names = databases.iter().flat_map(|database| Access::ALL.map(|access| access.name(database))).collect::<BTreeSet<_>>();
        let renewing = self.with_console(async |console| {
            let present = listed(console, "SHOW DATABASES", |row| row.try_get::<String, _>("name")).await?;
            Ok(reconnect(console, present.iter().filter(|name| names.contains(*name))).await?)
        });
        renewing.await?;
        let delayed = async |console: &mut PgConnection| {
            let former = servers(console).await?.into_iter().filter(|server| server.is_retired && names.contains(&server.database));
            Ok::<_, PostgresError>(former.map(|server| Access::parse(&server.database).0.to_owned()).collect::<BTreeSet<_>>())
        };
        self.settles(within, async |console| Ok(delayed(console).await?.is_empty())).await?;
        self.with_console(delayed).await
    }

    pub async fn retire_sessions(&self, processes: &[i32], within: Duration) -> Result<bool, PostgresError> {
        let retiring = self.with_console(async |console| {
            if servers(console).await?.iter().any(|server| processes.contains(&server.process) && !server.is_retired) {
                answer(console, "RECONNECT").await?;
            }
            Ok(())
        });
        retiring.await?;
        self.settles(within, async |console| Ok(!servers(console).await?.iter().any(|server| processes.contains(&server.process)))).await
    }
}

// --- [CONSOLE]

pub(crate) async fn answer(console: &mut PgConnection, command: impl SqlSafeStr) -> Result<Vec<PgRow>, sqlx::Error> { bounded(sqlx::raw_sql(command).fetch_all(console)).await }

pub(crate) async fn reconnect(console: &mut PgConnection, names: impl IntoIterator<Item: AsRef<str>>) -> Result<(), sqlx::Error> {
    for name in names {
        let argument = Some(identifier(name.as_ref())).filter(|argument| argument.len() <= MAX_IDENTIFIER_LENGTH).unwrap_or_default();
        answer(console, AssertSqlSafe(format!("RECONNECT {argument}"))).await?;
    }
    Ok(())
}

async fn unless_absent(console: &mut PgConnection, command: String, absent: &str) -> Result<(), sqlx::Error> {
    match answer(console, AssertSqlSafe(command)).await {
        Err(sqlx::Error::Database(refusal)) if refusal.message().starts_with(absent) => Ok(()),
        answered => answered.map(drop),
    }
}

pub(crate) async fn listed<T>(console: &mut PgConnection, command: &'static str, read: impl Fn(&PgRow) -> Result<T, sqlx::Error>) -> Result<Vec<T>, sqlx::Error> {
    answer(console, command).await?.iter().map(read).collect()
}

async fn clients(console: &mut PgConnection) -> Result<Vec<PooledClient>, sqlx::Error> {
    let clients = listed(console, "SHOW SOCKETS", |row| {
        let (id, is_signing_in) = (row.try_get::<i32, _>("id")?.cast_unsigned(), row.try_get::<&str, _>("state")? == "cl_login");
        Ok((row.try_get::<&str, _>("type")? == "C").then_some(PooledClient { id, user: row.try_get("user")?, database: row.try_get("database")?, is_signing_in }))
    });
    Ok(clients.await?.into_iter().flatten().collect())
}

async fn users(console: &mut PgConnection) -> Result<BTreeMap<String, UserLimits>, sqlx::Error> {
    let users = listed(console, "SHOW USERS", |row| {
        let Some(pool_size) = row.try_get::<Option<&str>, _>("pool_size")?.and_then(|size| size.trim().parse().ok()) else { return Ok(None) };
        Ok(Some((row.try_get("name")?, UserLimits { pool_size, connections: count(row, "max_user_connections")?, clients: count(row, "max_user_client_connections")? })))
    });
    Ok(users.await?.into_iter().flatten().collect())
}

pub(crate) async fn servers(console: &mut PgConnection) -> Result<Vec<PooledConnection>, sqlx::Error> {
    let read = |row: &PgRow| Ok(PooledConnection { database: row.try_get("database")?, process: row.try_get("remote_pid")?, is_retired: count(row, "close_needed")? > 0 });
    listed(console, "SHOW SERVERS", read).await
}

pub(crate) fn count(row: &PgRow, column: &str) -> Result<u64, sqlx::Error> {
    u64::try_from(row.try_get_unchecked::<i32, _>(column)?).map_err(|source| sqlx::Error::ColumnDecode { index: column.to_owned(), source: Box::new(source) })
}

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "docker")]
pub(crate) use self::routes::{Entry, entries};
#[cfg(feature = "docker")]
pub use self::routes::{Route, Routes, Timeline, Traffic};
