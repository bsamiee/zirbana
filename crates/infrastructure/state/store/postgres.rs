use core::fmt;

use async_trait::async_trait;
use bytes::Bytes;
use object_store::path::Path;
use object_store::{Result, UpdateVersion};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, Connection, PgPool};
use uuid::Uuid;

use super::{Store, Stored, failed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Postgres {
    pool: PgPool,
}

impl fmt::Display for Postgres {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let options = self.pool.connect_options();
        write!(out, "PostgreSQL {}:{}/{}", options.get_host(), options.get_port(), options.get_database().unwrap_or_else(|| options.get_username()))
    }
}

impl Postgres {
    pub async fn open(options: PgConnectOptions) -> Result<Self> {
        const TABLE: &str = "
            SELECT pg_advisory_xact_lock(hashtextextended('state_records', 0));
            CREATE TABLE IF NOT EXISTS state_records (
                key text COLLATE \"C\" PRIMARY KEY,
                version uuid NOT NULL DEFAULT uuidv7(),
                modified timestamptz NOT NULL DEFAULT clock_timestamp(),
                contents bytea NOT NULL
            )";
        let mut connection = options.connect().await.map_err(unanswered)?;
        let is_new = sqlx::query_scalar::<_, bool>("SELECT to_regclass('state_records') IS NULL").fetch_one(&mut connection).await.map_err(unanswered)?;
        if is_new {
            sqlx::raw_sql(TABLE).execute(&mut connection).await.map_err(unanswered)?;
        }
        connection.close().await.map_err(unanswered)?;
        Ok(Self { pool: PgPoolOptions::new().connect_lazy_with(options) })
    }
}

#[async_trait]
impl Store for Postgres {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> {
        let found = sqlx::query_as::<_, (Uuid, jiff_sqlx::Timestamp, Vec<u8>)>("SELECT version, modified, contents FROM state_records WHERE key = $1")
            .bind(key.as_ref())
            .fetch_optional(&self.pool)
            .await
            .map_err(unanswered)?;
        Ok(found.map(|(id, modified, contents)| Stored { version: version(id), modified: modified.to_jiff(), bytes: contents.into() }))
    }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        let statement = match at {
            None => sqlx::query_scalar("INSERT INTO state_records (key, contents) VALUES ($1, $2) ON CONFLICT (key) DO NOTHING RETURNING version"),
            Some(_) => sqlx::query_scalar("UPDATE state_records SET version = DEFAULT, modified = DEFAULT, contents = $2 WHERE key = $1 AND version = $3::uuid RETURNING version"),
        };
        let statement = statement.bind(key.as_ref()).bind(bytes.as_ref());
        let written = at.into_iter().fold(statement, |statement, held| statement.bind(held.version.as_deref())).fetch_optional(&self.pool).await;
        written.map(|written| written.map(version)).map_err(unanswered)
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> {
        let found = sqlx::query_scalar::<_, String>("SELECT key FROM state_records WHERE key ^@ ($1 || '/') ORDER BY key").bind(prefix.as_ref()).fetch_all(&self.pool).await.map_err(unanswered)?;
        found.into_iter().map(|key| Ok(Path::parse(key)?)).collect()
    }

    async fn remove(&self, key: &Path) -> Result<()> { sqlx::query("DELETE FROM state_records WHERE key = $1").bind(key.as_ref()).execute(&self.pool).await.map(drop).map_err(unanswered) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn version(id: Uuid) -> UpdateVersion { UpdateVersion { e_tag: None, version: Some(id.to_string()) } }

fn unanswered(source: sqlx::Error) -> object_store::Error { failed("PostgreSQL", source) }
