use core::error::Error;

use sqlx::PgPool;
use zirbana_jobs::PositiveDuration;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, Schema, StreamStorage};
use zirbana_postgres_tests::SharedServer;

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DEFINITIONS]

#[must_use]
pub fn local(name: &str) -> QueueDefinition {
    QueueDefinition { name: name.to_owned(), address: None, senders: Vec::new(), location: QueueLocation::Local { retention: PositiveDuration::week(), stream: None } }
}

#[must_use]
pub fn remote(name: &str) -> QueueDefinition { QueueDefinition { location: QueueLocation::Remote { app: "mail".to_owned(), database: None, is_stream: false }, ..local(name) } }

#[must_use]
pub fn stream(name: &str, storage: StreamStorage) -> QueueDefinition {
    QueueDefinition { location: QueueLocation::Local { retention: PositiveDuration::week(), stream: Some(storage) }, ..local(name) }
}

// --- [DATABASES]

pub async fn destination(source: &PgPool, receiver: &PgPool, name: &str) -> Result<String, Box<dyn Error>> {
    let route = sqlx::query_scalar::<_, String>("SELECT json_build_object(name, json_build_object('id', route, 'is_stream', stream))::text FROM jobs.queue WHERE name = $1");
    let route = route.bind(name).fetch_one(source).await?;
    Ok(sqlx::query_scalar("SELECT receiver::text FROM jobs.receiver($1::json)").bind(route).fetch_one(receiver).await?)
}

pub async fn installed(server: &SharedServer, purpose: &str, queues: &[QueueDefinition]) -> Result<PgPool, Box<dyn Error>> {
    let (pool, schema) = (server.pool(purpose).await?, Schema::default());
    schema.install(&mut *pool.acquire().await?).await?;
    for queue in queues {
        schema.define(&pool, queue).await?;
    }
    Ok(pool)
}
