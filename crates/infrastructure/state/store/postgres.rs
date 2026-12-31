use core::{fmt, future::ready, time::Duration};
use std::collections::BTreeSet;
use std::io::ErrorKind;

use async_trait::async_trait;
use backon::{ExponentialBuilder, Retryable};
use bytes::Bytes;
use futures::stream::{self, BoxStream, StreamExt};
use jiff::Timestamp;
use object_store::{Error, Result, UpdateVersion, path::Path};
use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use sqlx::{ConnectOptions, Connection, PgPool, error::DatabaseError};
use tokio::time::timeout;
use uuid::Uuid;

use super::{Store, Stored, failed};

// --- [VALUES] --------------------------------------------------------------------------

const REQUEST_TIMEOUT: Duration = Duration::from_mins(1);

const RECONNECTION: ExponentialBuilder =
    ExponentialBuilder::new().with_min_delay(Duration::from_millis(100)).with_max_delay(Duration::from_secs(2)).without_max_times().with_total_delay(Some(Duration::from_secs(10))).with_jitter();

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
                version uuid NOT NULL,
                modified timestamptz NOT NULL DEFAULT clock_timestamp(),
                contents bytea NOT NULL
            )";
        let options = options.extra_float_digits(None);
        let options = if options.get_application_name().is_none() { options.application_name(env!("CARGO_PKG_NAME")) } else { options };
        request(async || {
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
        const READ: &str = "SELECT version, modified, contents FROM public.state_records WHERE key = $1";
        let row = request(|| sqlx::query_as::<_, (Uuid, jiff_sqlx::Timestamp, Vec<u8>)>(READ).bind(key.as_ref()).fetch_optional(&self.pool)).await?;
        Ok(row.map(|(id, modified, contents)| Stored { version: version(id), modified: modified.to_jiff(), bytes: contents.into() }))
    }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        const CREATE: &str = "
            WITH written AS (INSERT INTO public.state_records (key, version, contents) VALUES ($1, $2, $3) ON CONFLICT (key) DO NOTHING RETURNING key, version)
            SELECT version FROM written CROSS JOIN LATERAL pg_notify('state_records', key)";
        const REPLACE: &str = "
            WITH written AS (UPDATE public.state_records SET version = $2, modified = DEFAULT, contents = $3 WHERE key = $1 AND version = $4::uuid RETURNING key, version)
            SELECT version FROM written CROSS JOIN LATERAL pg_notify('state_records', key)";
        const LARGEST: usize = 1_000_000_000;
        let oversized = || Error::NotSupported { source: format!("PostgreSQL keeps up to {LARGEST} bytes in one value, and `{key}` has {}. Keep the state in a bucket", bytes.len()).into() };
        (bytes.len() <= LARGEST).ok_or_else(oversized)?;
        let next = Uuid::new_v4();
        let writing = || {
            let statement = |text: &'static str| sqlx::query_scalar::<_, Uuid>(text).bind(key.as_ref()).bind(next).bind(bytes.as_ref());
            let statement = match at {
                None => statement(CREATE),
                Some(at) => statement(REPLACE).bind(at.version.as_deref()),
            };
            statement.fetch_optional(&self.pool)
        };
        let written = match request(writing).await? {
            None => self.read(key).await?.map(|stored| stored.version).filter(|current| *current == version(next)),
            Some(written) => Some(version(written)),
        };
        Ok(written)
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> {
        const LIST: &str = "SELECT key FROM public.state_records WHERE $1 = '' OR key ^@ ($1 || '/') ORDER BY key";
        let keys = request(|| sqlx::query_scalar::<_, String>(LIST).bind(prefix.as_ref()).fetch_all(&self.pool)).await?;
        keys.into_iter().map(|key| Ok(Path::parse(key)?)).collect()
    }

    async fn folders(&self, prefix: &Path) -> Result<BTreeSet<Path>> {
        const FOLDERS: &str = "
            SELECT DISTINCT split_part(name, '/', 1)
            FROM public.state_records CROSS JOIN LATERAL (SELECT CASE WHEN $1 = '' THEN key ELSE substr(key, length($1) + 2) END) AS below (name)
            WHERE ($1 = '' OR key ^@ ($1 || '/')) AND strpos(name, '/') > 0";
        let names = request(|| sqlx::query_scalar::<_, String>(FOLDERS).bind(prefix.as_ref()).fetch_all(&self.pool)).await?;
        names.into_iter().map(|name| Ok(Path::parse(format!("{prefix}/{name}"))?)).collect()
    }

    async fn remove(&self, key: &Path) -> Result<()> {
        const REMOVE: &str = "WITH removed AS (DELETE FROM public.state_records WHERE key = $1 RETURNING key) SELECT pg_notify('state_records', key) FROM removed";
        request(|| sqlx::query(REMOVE).bind(key.as_ref()).execute(&self.pool)).await.map(drop)
    }

    async fn time(&self) -> Result<Option<Timestamp>> {
        let now = request(|| sqlx::query_scalar::<_, jiff_sqlx::Timestamp>("SELECT clock_timestamp()").fetch_one(&self.pool)).await?;
        Ok(Some(now.to_jiff()))
    }

    async fn watch(&self, prefix: &Path) -> Result<BoxStream<'static, ()>> {
        let (options, prefix) = (PgConnectOptions::clone(&self.pool.connect_options()), prefix.clone());
        let listener = request(async || {
            let connection = PgPoolOptions::new().max_connections(1).max_lifetime(None).idle_timeout(None).connect_lazy_with(options.clone());
            let mut listener = PgListener::connect_with(&connection).await?;
            listener.eager_reconnect(false);
            listener.listen("state_records").await?;
            Ok(listener)
        });
        let notified = stream::unfold(listener.await?, async |mut listener| {
            let notification = listener.try_recv().await.ok().flatten()?;
            Some((notification, listener))
        });
        Ok(notified.filter(move |change| ready(Path::parse(change.payload()).is_ok_and(|key| key.prefix_matches(&prefix)))).map(drop).ready_chunks(usize::MAX).map(drop).boxed())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn version(id: Uuid) -> UpdateVersion { UpdateVersion { e_tag: None, version: Some(id.to_string()) } }

async fn request<T, Attempt: Future<Output = sqlx::Result<T>> + Send>(attempt: impl FnMut() -> Attempt + Send) -> Result<T> {
    timeout(REQUEST_TIMEOUT, attempt.retry(RECONNECTION).when(is_disconnected)).await.map_err(|elapsed| failed("PostgreSQL", elapsed))?.map_err(store_error)
}

fn is_disconnected(failure: &sqlx::Error) -> bool {
    const LOST: [ErrorKind; 5] = [ErrorKind::BrokenPipe, ErrorKind::ConnectionAborted, ErrorKind::ConnectionRefused, ErrorKind::ConnectionReset, ErrorKind::UnexpectedEof];
    const RESTARTING: [&str; 3] = ["57P01", "57P02", "57P03"];
    match failure {
        sqlx::Error::Io(source) => LOST.contains(&source.kind()),
        failure => failure.as_database_error().and_then(DatabaseError::code).is_some_and(|code| RESTARTING.contains(&&*code)),
    }
}

fn store_error(source: sqlx::Error) -> Error {
    let path = "public.state_records".to_owned();
    match source.as_database_error().and_then(DatabaseError::code).as_deref() {
        Some("28000" | "28P01") => Error::Unauthenticated { path, source: source.into() },
        Some("42501") => Error::PermissionDenied { path, source: source.into() },
        _ => failed("PostgreSQL", source),
    }
}
