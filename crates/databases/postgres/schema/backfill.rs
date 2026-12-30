use core::{num::NonZero, time::Duration};
use std::collections::BTreeMap;

use itertools::Itertools;
use sqlx::types::{Json, Text};
use sqlx::{AssertSqlSafe, FromRow, PgConnection};
use tokio::time::Instant;

use super::changes::Fill;
use crate::errors::PostgresError;
use crate::replication::{Lsn, is_followed};
use crate::server::{LOCAL_COMMIT, literal, milliseconds, poll};
use crate::statistics::Session;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Backfill<'step> {
    relation: &'step str,
    columns: &'step [Fill],
    lock_timeout: Duration,
    blocks: NonZero<u32>,
    written: Option<Lsn>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Batch {
    Filled { table: String, read_bytes: u64, total_bytes: u64, rows: u64 },
    Waiting(Obstruction),
    Complete,
}

#[derive(Debug, Clone, PartialEq, derive_more::Display)]
pub enum Obstruction {
    #[display("another session holds rows of {table}{}", oldest.as_ref().map_or_default(|oldest| format!(". The oldest transaction there is {oldest}")))]
    Rows { table: String, oldest: Option<Box<Session>> },
    #[display("another session locks {table}{}", oldest.as_ref().map_or_default(|oldest| format!(". The oldest lock there has {oldest}")))]
    Table { table: String, oldest: Option<Box<Session>> },
    #[display("a standby or the archive has not followed to {_0}")]
    Replication(Lsn),
    #[display("a batch of {_0} took longer than the lock timeout")]
    Time(String),
}

impl Obstruction {
    fn is_news(&self, reported: Option<&Self>) -> bool {
        let pid = |oldest: &Option<Box<Session>>| oldest.as_ref().map(|session| session.pid);
        match (self, reported) {
            (Self::Rows { table, oldest }, Some(Self::Rows { table: former, oldest: other })) | (Self::Table { table, oldest }, Some(Self::Table { table: former, oldest: other })) =>
                (table, pid(oldest)) != (former, pid(other)),
            (obstruction, reported) => Some(obstruction) != reported,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Complete,
    Unfinished(Option<Obstruction>),
}

#[derive(FromRow)]
struct Pending {
    table: Option<String>,
    types: Json<BTreeMap<String, Option<String>>>,
    read_blocks: i64,
    total_blocks: i64,
}

#[derive(FromRow)]
struct Progress {
    read: i64,
    blocks: i64,
    position: i64,
    block_size: i64,
    differing: i64,
    filled: i64,
    unstable: i64,
    written: Text<Lsn>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'step> Backfill<'step> {
    #[must_use]
    pub const fn new(relation: &'step str, columns: &'step [Fill], lock_timeout: Duration) -> Self { Self { relation, columns, lock_timeout, blocks: NonZero::<u32>::MIN, written: None } }

    pub async fn run(mut self, connection: &mut PgConnection, standstill: Duration, mut report: impl FnMut(&Batch)) -> Result<Outcome, PostgresError> {
        loop {
            let mut reported = None;
            let settling = poll(standstill, async || match self.advance(connection).await? {
                Batch::Waiting(obstruction) => {
                    obstruction.is_news(reported.as_ref()).then(|| report(&Batch::Waiting(obstruction.clone())));
                    reported = Some(obstruction.clone());
                    Ok(Err(obstruction))
                }
                batch => Ok(Ok(batch)),
            });
            match settling.await? {
                Ok(Batch::Complete) => break Ok(Outcome::Complete),
                Ok(batch) => report(&batch),
                Err(obstruction) => break Ok(Outcome::Unfinished(obstruction)),
            }
        }
    }

    pub async fn advance(&mut self, connection: &mut PgConnection) -> Result<Batch, PostgresError> {
        const PENDING: &str = "
            WITH tables AS MATERIALIZED (
                SELECT c.oid, format('%s.%I', c.relnamespace::regnamespace, c.relname) AS name, b.filled, (held.is_same AND b.position = b.blocks) IS TRUE AS is_through,
                       CASE WHEN held.is_same THEN b.position ELSE 0 END AS position,
                       CASE WHEN held.is_same THEN b.blocks ELSE pg_relation_size(c.oid) / current_setting('block_size')::bigint END AS blocks
                FROM (SELECT relid FROM pg_partition_tree($1::regclass) UNION SELECT $1::regclass) tree
                JOIN pg_class c ON c.oid = tree.relid AND c.relkind = 'r' LEFT JOIN schema_versions.backfill b ON b.relation = c.oid
                CROSS JOIN LATERAL (SELECT b.file = pg_relation_filenode(c.oid)) held(is_same)
            ), pending AS (SELECT oid, name FROM tables WHERE NOT (is_through AND filled = 0) ORDER BY is_through, oid LIMIT 1)
            SELECT (SELECT name FROM pending) AS \"table\", (
                SELECT coalesce(json_object_agg(name, format_type(a.atttypid, a.atttypmod)), '{}') FROM unnest($2::text[]) name
                LEFT JOIN pg_attribute a ON a.attrelid = $1::regclass AND a.attnum > 0 AND NOT a.attisdropped AND quote_ident(a.attname) = name
                WHERE NOT EXISTS (SELECT FROM schema_versions.column_rename r WHERE r.relation = $1::regclass AND r.current = name AND r.state = 'synchronized')
            ) AS types, coalesce(others.read, 0)::bigint AS read_blocks, coalesce(others.total, 0)::bigint AS total_blocks
            FROM set_config('search_path', '', true), (SELECT sum(position), sum(blocks) FROM tables WHERE oid IS DISTINCT FROM (SELECT oid FROM pending)) others(read, total)";
        if let Some(position) = self.written
            && !self.is_followed(connection, position).await?
        {
            return Ok(Batch::Waiting(Obstruction::Replication(position)));
        }
        let columns = self.columns.iter().map(|fill| fill.column.as_str()).collect_vec();
        let Pending { table, types: Json(types), read_blocks, total_blocks } = sqlx::query_as::<_, Pending>(PENDING).bind(self.relation).bind(columns).fetch_one(&mut *connection).await?;
        let Some(table) = table.filter(|_| !types.is_empty()) else { return Ok(Batch::Complete) };
        let batch = self.batch(&table, &types)?;
        let started = Instant::now();
        let answered = sqlx::raw_sql(AssertSqlSafe(batch)).fetch_all(&mut *connection).await.map_err(PostgresError::from);
        let elapsed = started.elapsed();
        let answers = match answered {
            Err(failure) if failure.code() == Some("57014") => {
                self.blocks = NonZero::<u32>::MIN;
                return Ok(Batch::Waiting(Obstruction::Time(table)));
            }
            Err(failure) if failure.code() == Some("55P03") => {
                let oldest = Session::oldest_holder(connection, &table, &["ShareLock", "ShareRowExclusiveLock", "ExclusiveLock", "AccessExclusiveLock"]).await?;
                return Ok(Batch::Waiting(Obstruction::Table { table, oldest: oldest.map(Box::new) }));
            }
            answered => answered?,
        };
        let Progress { read, blocks, position, block_size, differing, filled, unstable, written: Text(written) } = Progress::from_row(answers.last().ok_or(sqlx::Error::RowNotFound)?)?;
        (unstable == 0).ok_or_else(|| PostgresError::refused(format_args!("table `{table}`"), "gets another value each time its new column is computed"))?;
        self.blocks = self.following_blocks(read.cast_unsigned(), elapsed);
        self.written = Some(written);
        match filled {
            0 if differing > 0 => {
                let oldest = Session::oldest_holder(connection, &table, &["RowShareLock", "RowExclusiveLock"]).await?;
                Ok(Batch::Waiting(Obstruction::Rows { table, oldest: oldest.map(Box::new) }))
            }
            filled => {
                let [read_bytes, total_bytes] = [read_blocks + position, total_blocks + blocks].map(|blocks| (blocks * block_size).cast_unsigned());
                Ok(Batch::Filled { table, read_bytes, total_bytes, rows: filled.cast_unsigned() })
            }
        }
    }

    async fn is_followed(&self, connection: &mut PgConnection, position: Lsn) -> Result<bool, PostgresError> {
        let sees_followers = sqlx::query_scalar::<_, bool>("SELECT pg_has_role('pg_monitor', 'USAGE')").fetch_one(&mut *connection).await?;
        if sees_followers { is_followed(connection, position).await } else { Ok(true) }
    }

    fn following_blocks(&self, read: u64, elapsed: Duration) -> NonZero<u32> {
        let (read, target) = (u128::from(read.max(1)), self.lock_timeout.as_nanos() / 4);
        let blocks = (read * target / elapsed.as_nanos().max(1)).min(read * 2);
        NonZero::new(u32::try_from(blocks).unwrap_or(u32::MAX)).unwrap_or(NonZero::<u32>::MIN)
    }

    fn batch(&self, table: &str, types: &BTreeMap<String, Option<String>>) -> Result<String, PostgresError> {
        let fills = self.columns.iter().filter_map(|fill| Some((fill, types.get(&fill.column)?.as_deref())));
        let typed = fills.map(|(fill, data_type)| {
            let data_type = data_type.ok_or_else(|| PostgresError::refused(format_args!("table `{table}`"), format_args!("has no column `{}` to fill", fill.column)))?;
            Ok::<_, PostgresError>((fill, data_type))
        });
        let typed = typed.collect::<Result<Vec<_>, _>>()?;
        let differs = typed.iter().map(|(Fill { column, expression }, data_type)| format!("NOT record_image_eq(ROW({column}), ROW(CAST({expression} AS {data_type})))")).join(" OR ");
        let assigned = typed.iter().map(|(Fill { column, expression }, _)| format!("{column} = {expression}")).join(", ");
        let (limit, blocks, path) = (milliseconds(self.lock_timeout).max(1), self.blocks, literal(table));
        Ok(format!(
            "SET TRANSACTION ISOLATION LEVEL READ COMMITTED; SET LOCAL role TO DEFAULT; SET LOCAL search_path = ''; SET LOCAL row_security = off; {LOCAL_COMMIT};
            SELECT set_config('session_replication_role', 'replica', true) WHERE has_parameter_privilege('session_replication_role', 'SET');
            SET LOCAL lock_timeout = {limit}; LOCK TABLE ONLY {table} IN ROW EXCLUSIVE MODE; SET LOCAL statement_timeout = {limit};
            WITH pass AS MATERIALIZED (
                SELECT t.oid, t.file, coalesce(b.blocks, t.blocks) AS blocks, coalesce(b.position, 0) AS start, coalesce(b.filled, 0) AS filled
                FROM (SELECT oid, pg_relation_filenode(oid) AS file, pg_relation_size(oid) / current_setting('block_size')::bigint AS blocks FROM pg_class WHERE oid = {path}::regclass) t
                LEFT JOIN schema_versions.backfill b ON b.relation = t.oid AND b.file = t.file AND b.position < b.blocks
            ), batch AS MATERIALIZED (
                SELECT *, least(blocks, start + CASE start WHEN 0 THEN 1 ELSE {blocks} END) AS stop FROM pass
            ), differing AS MATERIALIZED (
                SELECT ctid FROM ONLY {table} WHERE ctid >= (SELECT format('(%s,0)', start)::tid FROM batch) AND ctid < (SELECT format('(%s,0)', stop)::tid FROM batch) AND ({differs})
            ), written AS (
                UPDATE ONLY {table} SET {assigned} WHERE ctid = ANY(ARRAY(
                    SELECT ctid FROM ONLY {table} WHERE ctid = ANY(ARRAY(SELECT ctid FROM differing)) AND ({differs}) FOR NO KEY UPDATE SKIP LOCKED
                )) RETURNING {differs} AS is_unstable
            ), counted AS (
                SELECT (SELECT count(*) FROM differing) AS differing, count(*) AS written, count(*) FILTER (WHERE is_unstable) AS unstable FROM written
            ), recorded AS (
                INSERT INTO schema_versions.backfill SELECT oid, file, blocks, CASE WHEN differing = written THEN stop ELSE start END, filled + written FROM batch, counted
                ON CONFLICT (relation) DO UPDATE SET (file, blocks, position, filled) = ROW(excluded.file, excluded.blocks, excluded.position, excluded.filled) RETURNING position
            )
            SELECT stop - start AS read, blocks, recorded.position, current_setting('block_size')::bigint AS block_size, differing, counted.written AS filled, unstable, \
                pg_current_wal_insert_lsn()::text AS written FROM batch, counted, recorded"
        ))
    }
}
