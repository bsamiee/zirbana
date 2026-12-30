use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, Connection, Executor};
use sqlx_sqlite::{Sqlite, SqliteAutoVacuum, SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use tokio::sync::OnceCell;
use uuid::Uuid;

use super::StoreError;

// --- [VALUES] --------------------------------------------------------------------------

const RETENTION: &str = "CREATE TABLE IF NOT EXISTS retention (subject TEXT PRIMARY KEY, age INTEGER NOT NULL, bytes INTEGER, backlog INTEGER) STRICT, WITHOUT ROWID;\n";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Database {
    path: PathBuf,
    persistent_schema: &'static str,
    derived_schema: &'static str,
    schema: Arc<OnceCell<Schema>>,
    reader: Arc<OnceCell<SqlitePool>>,
    writer: Arc<OnceCell<SqlitePool>>,
}

#[derive(Debug)]
struct Schema {
    empty: SqlitePool,
    persistent: Vec<SchemaObject>,
    derived: Vec<SchemaObject>,
}

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
struct SchemaObject {
    kind: String,
    name: String,
    owner: String,
    sql: String,
}

impl SchemaObject {
    fn identifier(&self) -> String { format!("\"{}\"", self.name.replace('"', "\"\"")) }

    async fn replace(&self, file: &mut SqliteConnection) -> sqlx::Result<()> {
        let (table, temporary) = (self.identifier(), Uuid::now_v7().simple().to_string());
        file.execute(AssertSqlSafe(format!("ALTER TABLE {table} RENAME TO \"{temporary}\"; {};", self.sql))).await?;
        let projection = sqlx::query_as::<_, (Option<String>, Option<String>)>(
            "
            SELECT group_concat(format('\"%w\"', prior.name)) FILTER (WHERE stated.hidden = 0),
                   group_concat(format('\"%w\" IS NOT NULL', prior.name), ' OR ') FILTER (WHERE stated.hidden IS NOT 0)
            FROM pragma_table_xinfo(?1) AS prior LEFT JOIN pragma_table_xinfo(?2) AS stated USING (name)
            WHERE prior.hidden = 0
            ",
        );
        let (shared, unclaimed) = projection.bind(&temporary).bind(&self.name).fetch_one(&mut *file).await?;
        let unclaimed = match shared {
            Some(_) => unclaimed,
            None => Some("TRUE".to_owned()),
        };
        if let Some(columns) = unclaimed {
            let lost = sqlx::query_scalar::<_, bool>(AssertSqlSafe(format!("SELECT EXISTS(SELECT 1 FROM \"{temporary}\" WHERE {columns})")));
            if lost.fetch_one(&mut *file).await? {
                return Err(sqlx::Error::Protocol(format!("no place in {table} for existing data where {columns}")));
            }
        }
        if let Some(columns) = shared {
            let copy = format!("INSERT OR ABORT INTO {table} ({columns}) SELECT {columns} FROM \"{temporary}\"");
            file.execute(AssertSqlSafe(copy)).await?;
        }
        if self.sql.to_ascii_uppercase().contains("AUTOINCREMENT") {
            let latest = sqlx::query(
                "
                INSERT INTO sqlite_sequence(name, seq)
                SELECT ?2, seq FROM sqlite_sequence WHERE name = ?1 AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = ?2);
                UPDATE sqlite_sequence SET seq = max(seq, coalesce((SELECT seq FROM sqlite_sequence WHERE name = ?1), 0)) WHERE name = ?2;
                ",
            );
            latest.bind(&temporary).bind(&self.name).execute(&mut *file).await?;
        }
        file.execute(AssertSqlSafe(format!("DROP TABLE \"{temporary}\""))).await?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, sqlx::Type)]
#[serde(transparent)]
#[sqlx(transparent)]
pub struct UnixNanos(i64);

impl From<Timestamp> for UnixNanos {
    fn from(at: Timestamp) -> Self {
        let nanos = at.as_nanosecond();
        Self(i64::try_from(nanos).unwrap_or(if nanos < 0 { i64::MIN } else { i64::MAX }))
    }
}

impl From<UnixNanos> for Timestamp {
    fn from(UnixNanos(nanos): UnixNanos) -> Self { Self::from_nanosecond(nanos.into()).unwrap_or(Self::UNIX_EPOCH) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Database {
    #[must_use]
    pub fn new(path: &Path, persistent_schema: &'static str) -> Self {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        Self { path, persistent_schema, derived_schema: "", schema: Arc::default(), reader: Arc::default(), writer: Arc::default() }
    }

    pub(super) fn with_derived_schema(self, derived_schema: &'static str) -> Self { Self { derived_schema, ..self } }

    pub async fn reader(&self) -> Result<SqlitePool, StoreError> {
        let reader = match self.reader.get() {
            None if !fs_err::tokio::try_exists(&self.path).await.map_err(|source| self.unopened(source.into()))? => self.schema().await.map(|schema| &schema.empty),
            _ => self.reader.get_or_try_init(|| self.open_reader()).await,
        };
        reader.cloned().map_err(|error| self.unopened(error))
    }

    pub async fn writer(&self) -> Result<&SqlitePool, StoreError> { self.writer.get_or_try_init(|| self.create()).await.map_err(|error| self.unopened(error)) }

    fn unopened(&self, error: sqlx::Error) -> StoreError { StoreError::Open { path: self.path.clone(), error } }

    async fn open_reader(&self) -> sqlx::Result<SqlitePool> {
        let pool = SqlitePoolOptions::new().connect_with(SqliteConnectOptions::new().filename(&self.path).read_only(true)).await?;
        let (Schema { persistent, derived, .. }, stored) = (self.schema().await?, schema_objects(&pool).await?);
        if !persistent.iter().chain(derived).all(|object| stored.contains(object)) {
            self.writer.get_or_try_init(|| self.create()).await?;
        }
        Ok(pool)
    }

    async fn schema(&self) -> sqlx::Result<&Schema> {
        let stated = async || {
            let empty = SqlitePoolOptions::new().max_connections(1).idle_timeout(None).max_lifetime(None).connect_with(SqliteConnectOptions::new().in_memory(true)).await?;
            empty.execute(AssertSqlSafe([RETENTION, self.persistent_schema].concat())).await?;
            let persistent = schema_objects(&empty).await?;
            empty.execute(self.derived_schema).await?;
            let derived = schema_objects(&empty).await?.into_iter().filter(|object| !persistent.contains(object)).collect();
            Ok::<_, sqlx::Error>(Schema { empty, persistent, derived })
        };
        self.schema.get_or_try_init(stated).await
    }

    async fn create(&self) -> sqlx::Result<SqlitePool> {
        fs_err::tokio::create_dir_all(self.path.parent().unwrap_or(&self.path)).await?;
        let options = SqliteConnectOptions::new().filename(&self.path).create_if_missing(true).auto_vacuum(SqliteAutoVacuum::Full).journal_mode(SqliteJournalMode::Wal);
        let mut file = SqliteConnection::connect_with(&options.clone().foreign_keys(false).pragma("legacy_alter_table", "ON")).await?;
        let mut transaction = file.begin_with("BEGIN IMMEDIATE").await?;
        let (Schema { persistent, derived, .. }, stored) = (self.schema().await?, schema_objects(&mut *transaction).await?);
        let replaced =
            persistent.iter().filter(|table| table.kind == "table" && stored.iter().any(|object| object.kind == "table" && object.name == table.name && object.sql != table.sql)).collect::<Vec<_>>();
        let is_reset = derived.iter().any(|object| matches!(&*object.kind, "table" | "trigger") && !stored.contains(object));
        let changed = stored.iter().filter(|object| {
            let owned = |declared: &SchemaObject| declared.kind == object.kind && declared.name == object.name && declared.owner == object.owner;
            persistent.iter().any(owned) && object.kind != "table" && !persistent.contains(object) || derived.iter().any(owned) && (is_reset || !derived.contains(object))
        });
        for object in changed {
            transaction.execute(AssertSqlSafe(format!("DROP {} IF EXISTS {}", object.kind, object.identifier()))).await?;
        }
        for table in &replaced {
            table.replace(&mut transaction).await?;
        }
        let schema = [RETENTION, self.persistent_schema, self.derived_schema].concat();
        transaction.execute(AssertSqlSafe(schema)).await?;
        let attached = stored
            .iter()
            .filter(|object| object.kind != "table" && replaced.iter().any(|table| object.owner == table.name) && !persistent.iter().chain(derived).any(|declared| declared.name == object.name));
        for object in attached {
            transaction.execute(AssertSqlSafe(object.sql.as_str())).await?;
        }
        transaction.commit().await?;
        file.close().await?;
        SqlitePoolOptions::new().max_connections(1).connect_with(options).await
    }

    pub async fn retention(&self) -> Result<BTreeMap<String, Duration>, StoreError> {
        let ages = sqlx::query_as::<_, (String, u64)>("SELECT subject, age FROM retention").fetch_all(&self.reader().await?).await?;
        Ok(ages.into_iter().map(|(subject, age)| (subject, Duration::from_nanos(age))).collect())
    }

    pub async fn retain(&self, subject: &str, age: Duration) -> Result<(), StoreError> {
        let upsert = sqlx::query("INSERT INTO retention (subject, age) VALUES (?, ?) ON CONFLICT (subject) DO UPDATE SET age = excluded.age");
        upsert.bind(subject).bind(i64::try_from(age.as_nanos()).unwrap_or(i64::MAX)).execute(self.writer().await?).await?;
        Ok(())
    }
}

async fn schema_objects(database: impl Executor<'_, Database = Sqlite>) -> sqlx::Result<Vec<SchemaObject>> {
    sqlx::query_as(
        "
        SELECT type AS kind, name, tbl_name AS owner, sql FROM sqlite_schema
        WHERE sql IS NOT NULL AND name <> 'sqlite_sequence' AND name NOT IN (SELECT name FROM pragma_table_list WHERE type = 'shadow')
        ",
    )
    .fetch_all(database)
    .await
}
