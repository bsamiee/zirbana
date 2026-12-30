use core::error::Error;
use core::num::NonZero;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{AssertSqlSafe, PgPool};
use zirbana_jobs::PositiveDuration;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, QueueStorage, Schema, StreamStorage};
use zirbana_postgres_tests::SharedServer;

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DEFINITIONS]

#[must_use]
pub fn stored(name: &str, stream: Option<StreamStorage>) -> QueueDefinition<QueueStorage> {
    QueueDefinition { name: name.to_owned(), address: None, senders: Vec::new(), location: QueueStorage { retention: PositiveDuration::week(), stream } }
}

#[must_use]
pub fn local(name: &str) -> QueueDefinition {
    let QueueDefinition { name, address, senders, location } = stored(name, None);
    QueueDefinition { name, address, senders, location: QueueLocation::Local(location) }
}

#[must_use]
pub fn remote(name: &str) -> QueueDefinition { QueueDefinition { location: QueueLocation::Remote { destination: Some("mail".to_owned()), receiver: None, is_stream: false }, ..local(name) } }

#[must_use]
pub fn stream(name: &str, storage: StreamStorage) -> QueueDefinition {
    QueueDefinition { location: QueueLocation::Local(QueueStorage { retention: PositiveDuration::week(), stream: Some(storage) }), ..local(name) }
}

// --- [DATABASES]

pub async fn receiver(source: &PgPool, target: &PgPool, destination: &str) -> Result<String, sqlx::Error> {
    let routes = sqlx::query_scalar::<_, String>("SELECT jobs.routes($1)::text").bind(destination).fetch_one(source).await?;
    let answer = sqlx::query_scalar::<_, String>("SELECT jobs.receiver($1::json)::text").bind(routes).fetch_one(target).await?;
    sqlx::query("SELECT jobs.open_routes($1::json)").bind(&answer).execute(source).await?;
    Ok(answer)
}

#[must_use]
pub fn trusted(port: NonZero<u16>, database: &str) -> PgPool {
    let options = PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(port.get()).username("postgres").database(database).ssl_mode(PgSslMode::Disable);
    PgPoolOptions::new().max_connections(4).connect_lazy_with(options)
}

pub async fn created(port: NonZero<u16>, database: &str, queue: &QueueDefinition) -> Result<PgPool, Box<dyn Error>> {
    let (pool, schema) = (trusted(port, database), Schema::default());
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {database}"))).execute(&trusted(port, "postgres")).await?;
    schema.install(&mut *pool.acquire().await?).await?;
    schema.define(&pool, queue).await?;
    Ok(pool)
}

pub async fn installed(server: &SharedServer, purpose: &str, queues: &[QueueDefinition]) -> Result<PgPool, Box<dyn Error>> {
    let (pool, schema) = (server.pool(purpose).await?, Schema::default());
    schema.install(&mut *pool.acquire().await?).await?;
    for queue in queues {
        schema.define(&pool, queue).await?;
    }
    Ok(pool)
}
