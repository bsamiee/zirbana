use core::error::Error;
use core::num::NonZero;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{AssertSqlSafe, PgPool};
use zirbana_jobs::PositiveDuration;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, QueueStorage, Schema, StreamStorage};
use zirbana_postgres_tests::{Database, SharedServer};

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DEFINITIONS]

pub fn stored(name: &str, stream: Option<StreamStorage>) -> QueueDefinition<QueueStorage> {
    QueueDefinition { name: name.to_owned(), address: None, senders: Vec::new(), location: QueueStorage { retention: PositiveDuration::week(), stream } }
}

pub fn local(name: &str) -> QueueDefinition {
    let QueueDefinition { name, address, senders, location } = stored(name, None);
    QueueDefinition { name, address, senders, location: QueueLocation::Local(location) }
}

pub fn remote(name: &str) -> QueueDefinition { relayed_to("mail", name) }

pub fn relayed_to(destination: &str, name: &str) -> QueueDefinition {
    QueueDefinition { location: QueueLocation::Remote { destination: Some(destination.to_owned()), receiver: None, is_stream: false }, ..local(name) }
}

pub fn stream(name: &str, storage: StreamStorage) -> QueueDefinition {
    QueueDefinition { location: QueueLocation::Local(QueueStorage { retention: PositiveDuration::week(), stream: Some(storage) }), ..local(name) }
}

// --- [DATABASES]

pub async fn receiver(source: &PgPool, target: &PgPool, destination: &str) -> Result<String, sqlx::Error> {
    let asked = sqlx::query_scalar::<_, String>("SELECT batch::text FROM jobs.next_batch($1, NULL)").bind(destination).fetch_one(source).await?;
    sqlx::query_scalar("SELECT jobs.accept_messages($1::json)::text").bind(asked).fetch_one(target).await
}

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

pub async fn installed(server: &SharedServer, purpose: &str, queues: &[QueueDefinition]) -> Result<Database, Box<dyn Error>> {
    let (database, schema) = (server.database(purpose).await?, Schema::default());
    schema.install(&mut *database.pool.acquire().await?).await?;
    for queue in queues {
        schema.define(&database.pool, queue).await?;
    }
    Ok(database)
}
