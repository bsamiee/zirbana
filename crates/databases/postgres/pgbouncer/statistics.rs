use core::fmt;
use core::time::Duration;

use futures::TryStreamExt;
use jiff::Timestamp;
use serde::Serialize;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row, TypeInfo, ValueRef};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "opentelemetry")]
mod metrics;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct PoolerSample {
    pub time: Timestamp,
    #[serde(rename = "pools")]
    entries: Vec<Pool>,
}

#[derive(Debug, Clone, Serialize)]
struct Pool {
    database: String,
    user: String,
    mode: Option<String>,
    clients: [u64; 2],
    servers: [u64; 4],
    oldest_wait: Duration,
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
