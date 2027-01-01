use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, Connection, Decode, Executor, Transaction, Type};
use sqlx_sqlite::{Sqlite, SqliteAutoVacuum, SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use tokio::sync::OnceCell;
use uuid::Uuid;

use super::StoreError;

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

impl Database {
    const SHARED_SCHEMA: &str = include_str!("database.sql");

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

    pub async fn begin(&self) -> Result<Transaction<'static, Sqlite>, StoreError> { Ok(self.writer().await?.begin_with("begin immediate").await?) }

    pub async fn position<Position: for<'row> Decode<'row, Sqlite> + Type<Sqlite> + Send + Unpin>(&self, source: &str) -> Result<Option<Position>, StoreError> {
        Ok(sqlx::query_scalar("select position from checkpoint where source = ?").bind(source).fetch_optional(&self.reader().await?).await?)
    }

    fn unopened(&self, source: sqlx::Error) -> StoreError { StoreError::Open { path: self.path.clone(), source } }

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
            empty.execute(AssertSqlSafe([Self::SHARED_SCHEMA, self.persistent_schema].concat())).await?;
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
        let mut transaction = file.begin_with("begin immediate").await?;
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
        let schema = [Self::SHARED_SCHEMA, self.persistent_schema, self.derived_schema].concat();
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
        let columns = sqlx::query_as::<_, (Option<String>, String)>(
            "
            select group_concat(format('\"%w\"', prior.name)) filter (where stated.hidden = 0), iif(count(*) filter (where stated.hidden = 0) = 0, 'TRUE',
                   ifnull(group_concat(format('\"%w\" IS NOT NULL', prior.name), ' OR ') filter (where stated.hidden is not 0), 'FALSE'))
            from pragma_table_xinfo(?1) as prior left join pragma_table_xinfo(?2) as stated using (name)
            where prior.hidden = 0
            ",
        );
        let (shared, unclaimed) = columns.bind(&former).bind(&self.name).fetch_one(&mut *file).await?;
        let lost = sqlx::query_scalar::<_, bool>(AssertSqlSafe(format!("SELECT EXISTS(SELECT 1 FROM \"{former}\" WHERE {unclaimed})")));
        let is_lost = lost.fetch_one(&mut *file).await?;
        (!is_lost).ok_or_else(|| sqlx::Error::Protocol(format!("no place in {table} for existing data where {unclaimed}")))?;
        if let Some(columns) = shared {
            file.execute(AssertSqlSafe(format!("INSERT OR ABORT INTO {table} ({columns}) SELECT {columns} FROM \"{former}\""))).await?;
        }
        if self.sql.to_ascii_uppercase().contains("AUTOINCREMENT") {
            let latest = sqlx::query("delete from sqlite_sequence where name = ?1; update sqlite_sequence set name = ?1 where name = ?2;");
            latest.bind(&self.name).bind(&former).execute(&mut *file).await?;
        }
        file.execute(AssertSqlSafe(format!("DROP TABLE \"{former}\""))).await.map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn schema_objects(database: impl Executor<'_, Database = Sqlite>) -> sqlx::Result<Vec<SchemaObject>> {
    sqlx::query_as(
        "
        select type as kind, name, tbl_name as owner, sql from sqlite_schema
        where sql is not null and name <> 'sqlite_sequence' and name not in (select name from pragma_table_list where type = 'shadow')
        ",
    )
    .fetch_all(database)
    .await
}
