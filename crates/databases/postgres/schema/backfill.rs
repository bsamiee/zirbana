use core::mem::{discriminant, replace};
use core::{num::NonZero, time::Duration};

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

impl<'step> Backfill<'step> {
    pub const fn new(relation: &'step str, columns: &'step [Fill], lock_timeout: Duration) -> Self { Self { relation, columns, lock_timeout, blocks: NonZero::<u32>::MIN, written: None } }

    pub async fn run(&mut self, connection: &mut PgConnection, standstill: Duration, mut report: impl FnMut(&Batch)) -> Result<(), PostgresError> {
        loop {
            let mut reported = None;
            let settling = poll(standstill, async || match self.advance(connection).await? {
                Some(Batch::Waiting(obstruction)) => {
                    let news = Some((discriminant(&obstruction), obstruction.holder()));
                    (replace(&mut reported, news) != news).then(|| report(&Batch::Waiting(obstruction.clone())));
                    Ok(Err(obstruction))
                }
                batch => Ok(Ok(batch)),
            });
            match settling.await? {
                Ok(None) => break Ok(()),
                Ok(Some(batch)) => report(&batch),
                Err(obstruction) => {
                    let database = sqlx::query_scalar("SELECT current_database()::text").fetch_one(&mut *connection).await?;
                    break Err(PostgresError::Filling { database, relation: self.relation.to_owned(), obstruction });
                }
            }
        }
    }

    pub(crate) async fn pending(&self, connection: &mut PgConnection) -> Result<Option<Pending>, sqlx::Error> {
        const PENDING: &str = "
            WITH tables AS MATERIALIZED (
                SELECT c.oid, format('%s.%I', c.relnamespace::regnamespace, c.relname) AS name, b.filled, (held.is_same AND b.position = b.blocks) IS TRUE AS is_through,
                       CASE WHEN held.is_same THEN b.position ELSE 0 END AS position,
                       CASE WHEN held.is_same THEN b.blocks ELSE pg_relation_size(c.oid) / current_setting('block_size')::bigint END AS blocks
                FROM (SELECT relid FROM pg_partition_tree($1::regclass) UNION SELECT $1::regclass) tree
                JOIN pg_class c ON c.oid = tree.relid AND c.relkind = 'r' LEFT JOIN schema_versions.backfill b ON b.relation = c.oid
                CROSS JOIN LATERAL (SELECT b.file = pg_relation_filenode(c.oid) AND b.columns = $2) held(is_same)
            ), pending AS (SELECT oid, name FROM tables WHERE NOT (is_through AND filled = 0) ORDER BY is_through, oid LIMIT 1)
            SELECT (SELECT name FROM pending) AS \"table\", (
                SELECT json_build_array(string_agg(format('NOT record_image_eq(ROW(%s), ROW(CAST(%s AS %s)))', name, expression, coalesce(format_type(a.atttypid, a.atttypmod), 'text')), ' OR '),
                    string_agg(format('%s = %s', name, expression), ', ')) FROM jsonb_to_recordset($2) fill(\"column\" text, expression text) CROSS JOIN LATERAL (SELECT fill.\"column\") named(name)
                LEFT JOIN pg_attribute a ON a.attrelid = $1::regclass AND a.attnum > 0 AND NOT a.attisdropped AND quote_ident(a.attname) = name
                WHERE NOT EXISTS (SELECT FROM schema_versions.column_rename r WHERE r.relation = $1::regclass AND r.current = name AND r.is_filled) HAVING count(*) > 0
            ) AS fills, coalesce(others.read, 0)::bigint AS read_blocks, coalesce(others.total, 0)::bigint AS total_blocks
            FROM set_config('search_path', '', true), (SELECT sum(position), sum(blocks) FROM tables WHERE oid IS DISTINCT FROM (SELECT oid FROM pending)) others(read, total)";
        let (table, fills, read_blocks, total_blocks) =
            sqlx::query_as::<_, (Option<String>, Option<Json<[String; 2]>>, i64, i64)>(PENDING).bind(self.relation).bind(Json(self.columns)).fetch_one(connection).await?;
        Ok(table.zip(fills).map(|(table, Json(fills))| Pending { table, fills, read_blocks, total_blocks }))
    }

    pub async fn advance(&mut self, connection: &mut PgConnection) -> Result<Option<Batch>, PostgresError> {
        if let Some(position) = self.written
            && !is_followed(connection, position).await?
        {
            return Ok(Some(Batch::Waiting(Obstruction::Replication(position))));
        }
        let Some(Pending { table, fills: [differs, assigned], read_blocks, total_blocks }) = self.pending(&mut *connection).await? else { return Ok(None) };
        let started = Instant::now();
        let answered = sqlx::raw_sql(AssertSqlSafe(self.batch(&table, &differs, &assigned))).fetch_all(&mut *connection).await.map_err(PostgresError::from);
        let elapsed = started.elapsed();
        let answers = match answered {
            Err(failure) if failure.code() == Some("57014") => {
                self.blocks = NonZero::<u32>::MIN;
                return Ok(Some(Batch::Waiting(Obstruction::Time(table))));
            }
            Err(failure) if failure.code() == Some("55P03") => {
                let oldest = Session::oldest_holder(connection, &table, &["ShareLock", "ShareRowExclusiveLock", "ExclusiveLock", "AccessExclusiveLock"]).await?;
                return Ok(Some(Batch::Waiting(Obstruction::Table { table, oldest: oldest.map(Box::new) })));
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
                Ok(Some(Batch::Waiting(Obstruction::Rows { table, oldest: oldest.map(Box::new) })))
            }
            filled => {
                let [read_bytes, total_bytes] = [read_blocks + position, total_blocks + blocks].map(|blocks| (blocks * block_size).cast_unsigned());
                Ok(Some(Batch::Filled { table, read_bytes, total_bytes, rows: filled.cast_unsigned() }))
            }
        }
    }

    fn following_blocks(&self, read: u64, elapsed: Duration) -> NonZero<u32> {
        let (read, target) = (u128::from(read.max(1)), self.lock_timeout.as_nanos() / 4);
        let blocks = (read * target / elapsed.as_nanos().max(1)).min(read * 2);
        NonZero::new(u32::try_from(blocks).unwrap_or(u32::MAX)).unwrap_or(NonZero::<u32>::MIN)
    }

    fn batch(&self, table: &str, differs: &str, assigned: &str) -> String {
        let (limit, blocks, path) = (milliseconds(self.lock_timeout).max(1), self.blocks, literal(table));
        let columns = literal(&serde_json::json!(self.columns).to_string());
        format!(
            "SET TRANSACTION ISOLATION LEVEL READ COMMITTED; SET LOCAL role TO DEFAULT; SET LOCAL search_path = ''; SET LOCAL row_security = off; {LOCAL_COMMIT};
            SELECT set_config('session_replication_role', 'replica', true) WHERE has_parameter_privilege('session_replication_role', 'SET');
            SET LOCAL lock_timeout = {limit}; LOCK TABLE ONLY {table} IN ROW EXCLUSIVE MODE; SET LOCAL statement_timeout = {limit};
            WITH pass AS MATERIALIZED (
                SELECT t.oid, t.file, coalesce(b.blocks, t.blocks) AS blocks, coalesce(b.position, 0) AS start, coalesce(b.filled, 0) AS filled
                FROM (SELECT oid, pg_relation_filenode(oid) AS file, pg_relation_size(oid) / current_setting('block_size')::bigint AS blocks FROM pg_class WHERE oid = {path}::regclass) t
                LEFT JOIN schema_versions.backfill b ON b.relation = t.oid AND b.columns = {columns} AND b.file = t.file AND b.position < b.blocks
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
                INSERT INTO schema_versions.backfill
                    SELECT oid, {columns}::jsonb, file, blocks, CASE WHEN differing = written THEN stop ELSE start END, filled + written FROM batch, counted
                ON CONFLICT (relation) DO UPDATE SET
                    (columns, file, blocks, position, filled) = ROW(excluded.columns, excluded.file, excluded.blocks, excluded.position, excluded.filled) RETURNING position
            )
            SELECT stop - start AS read, blocks, recorded.position, current_setting('block_size')::bigint AS block_size, differing, counted.written AS filled, unstable, \
                pg_current_wal_insert_lsn()::text AS written FROM batch, counted, recorded"
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Batch {
    Filled { table: String, read_bytes: u64, total_bytes: u64, rows: u64 },
    Waiting(Obstruction),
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
    fn holder(&self) -> Option<u32> { if let Self::Rows { oldest, .. } | Self::Table { oldest, .. } = self { oldest.as_ref().map(|session| session.pid) } else { None } }
}

pub(crate) struct Pending {
    table: String,
    fills: [String; 2],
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
