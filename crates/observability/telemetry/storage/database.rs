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

    fn names(&self, other: &Self) -> bool { (&self.kind, &self.name) == (&other.kind, &other.name) }

    async fn replace(&self, file: &mut SqliteConnection) -> sqlx::Result<()> {
        let (table, former) = (self.identifier(), Uuid::now_v7().simple().to_string());
        file.execute(AssertSqlSafe(format!("ALTER TABLE {table} RENAME TO \"{former}\"; {};", self.sql))).await?;
        let columns = sqlx::query_as::<_, (Option<String>, Option<String>)>(
            "
            SELECT group_concat(format('\"%w\"', prior.name)) FILTER (WHERE stated.hidden = 0),
                   iif(count(*) FILTER (WHERE stated.hidden = 0) = 0, 'TRUE', group_concat(format('\"%w\" IS NOT NULL', prior.name), ' OR ') FILTER (WHERE stated.hidden IS NOT 0))
            FROM pragma_table_xinfo(?1) AS prior LEFT JOIN pragma_table_xinfo(?2) AS stated USING (name)
            WHERE prior.hidden = 0
            ",
        );
        let (shared, unclaimed) = columns.bind(&former).bind(&self.name).fetch_one(&mut *file).await?;
        if let Some(values) = unclaimed {
            let lost = sqlx::query_scalar::<_, bool>(AssertSqlSafe(format!("SELECT EXISTS(SELECT 1 FROM \"{former}\" WHERE {values})")));
            let is_lost = lost.fetch_one(&mut *file).await?;
            (!is_lost).ok_or_else(|| sqlx::Error::Protocol(format!("no place in {table} for existing data where {values}")))?;
        }
        if let Some(columns) = shared {
            file.execute(AssertSqlSafe(format!("INSERT OR ABORT INTO {table} ({columns}) SELECT {columns} FROM \"{former}\""))).await?;
        }
        if self.sql.to_ascii_uppercase().contains("AUTOINCREMENT") {
            let latest = sqlx::query("DELETE FROM sqlite_sequence WHERE name = ?1; UPDATE sqlite_sequence SET name = ?1 WHERE name = ?2;");
            latest.bind(&self.name).bind(&former).execute(&mut *file).await?;
        }
        file.execute(AssertSqlSafe(format!("DROP TABLE \"{former}\""))).await.map(drop)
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
        let is_indexed = derived.iter().all(|object| stored.contains(object));
        let outdated = stored.iter().filter(|object| {
            let is_changed = object.kind != "table" && persistent.iter().any(|declared| declared.names(object) && declared != *object);
            is_changed || !is_indexed && derived.iter().any(|declared| declared.names(object))
        });
        for object in outdated {
            transaction.execute(AssertSqlSafe(format!("DROP {} IF EXISTS {}", object.kind, object.identifier()))).await?;
        }
        let replaced = persistent.iter().filter(|table| table.kind == "table" && stored.iter().any(|object| object.names(table) && object != *table)).collect::<Vec<_>>();
        for table in &replaced {
            table.replace(&mut transaction).await?;
        }
        let schema = [RETENTION, self.persistent_schema, self.derived_schema].concat();
        transaction.execute(AssertSqlSafe(schema)).await?;
        let own = stored.iter().filter(|object| !persistent.iter().chain(derived).any(|declared| declared.names(object)));
        for object in own.filter(|object| replaced.iter().any(|table| object.owner == table.name)) {
            transaction.execute(AssertSqlSafe(object.sql.as_str())).await?;
        }
        transaction.commit().await?;
        file.close().await?;
        SqlitePoolOptions::new().max_connections(1).connect_with(options).await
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
