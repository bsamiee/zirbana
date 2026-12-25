use core::fmt;
use core::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use object_store::path::Path;
use object_store::{Error, Result, UpdateVersion};
use sqlx::error::DatabaseError;
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, Connection, PgPool};
use tokio::time::timeout;
use uuid::Uuid;

use super::{Store, Stored, failed};

// --- [VALUES] --------------------------------------------------------------------------

const ANSWER: Duration = Duration::from_mins(1);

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
            CREATE TABLE IF NOT EXISTS public.state_records (
                key text COLLATE \"C\" PRIMARY KEY,
                version uuid NOT NULL DEFAULT gen_random_uuid(),
                modified timestamptz NOT NULL DEFAULT clock_timestamp(),
                contents bytea NOT NULL
            )";
        let options = options.extra_float_digits(None);
        let options = if options.get_application_name().is_none() { options.application_name(env!("CARGO_PKG_NAME")) } else { options };
        answered(async {
            let mut connection = options.connect().await?;
            let is_new = sqlx::query_scalar::<_, bool>("SELECT to_regclass('public.state_records') IS NULL").fetch_one(&mut connection).await?;
            if is_new {
                sqlx::raw_sql(TABLE).execute(&mut connection).await?;
            }
            drop(connection.close().await);
            Ok::<_, sqlx::Error>(())
        })
        .await?;
        Ok(Self { pool: PgPool::connect_lazy_with(options) })
    }
}

#[async_trait]
impl Store for Postgres {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> {
        let statement = sqlx::query_as::<_, (Uuid, jiff_sqlx::Timestamp, Vec<u8>)>("SELECT version, modified, contents FROM public.state_records WHERE key = $1").bind(key.as_ref());
        let found = answered(statement.fetch_optional(&self.pool)).await?;
        Ok(found.map(|(id, modified, contents)| Stored { version: version(id), modified: modified.to_jiff(), bytes: contents.into() }))
    }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        const CREATE: &str = "INSERT INTO public.state_records (key, contents) VALUES ($1, $2) ON CONFLICT (key) DO NOTHING RETURNING version";
        const REPLACE: &str = "UPDATE public.state_records SET version = DEFAULT, modified = DEFAULT, contents = $2 WHERE key = $1 AND version = $3::uuid RETURNING version";
        let statement = match at {
            None => sqlx::query_scalar(CREATE).bind(key.as_ref()).bind(bytes.as_ref()),
            Some(held) => sqlx::query_scalar(REPLACE).bind(key.as_ref()).bind(bytes.as_ref()).bind(held.version.as_deref()),
        };
        Ok(answered(statement.fetch_optional(&self.pool)).await?.map(version))
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> {
        let statement = sqlx::query_scalar::<_, String>("SELECT key FROM public.state_records WHERE $1 = '' OR key ^@ ($1 || '/') ORDER BY key").bind(prefix.as_ref());
        answered(statement.fetch_all(&self.pool)).await?.into_iter().map(|key| Ok(Path::parse(key)?)).collect()
    }

    async fn remove(&self, key: &Path) -> Result<()> { answered(sqlx::query("DELETE FROM public.state_records WHERE key = $1").bind(key.as_ref()).execute(&self.pool)).await.map(drop) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn version(id: Uuid) -> UpdateVersion { UpdateVersion { e_tag: None, version: Some(id.to_string()) } }

async fn answered<T>(asked: impl Future<Output = sqlx::Result<T>> + Send) -> Result<T> { timeout(ANSWER, asked).await.map_err(|elapsed| failed("PostgreSQL", elapsed))?.map_err(unanswered) }

fn unanswered(source: sqlx::Error) -> Error {
    let path = "public.state_records".to_owned();
    match source.as_database_error().and_then(DatabaseError::code).as_deref() {
        Some("28000" | "28P01") => Error::Unauthenticated { path, source: source.into() },
        Some("42501") => Error::PermissionDenied { path, source: source.into() },
        _ => failed("PostgreSQL", source),
    }
}
