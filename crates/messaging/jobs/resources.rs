use sqlx::PgExecutor;
use uuid::Uuid;
use zirbana_resources::{Queue, QueueReceiver, QueueSender, Secret, Stream};

use crate::errors::JobsError;
use crate::job::{InitialPosition, NewJob};
use crate::postgres::Postgres;
use crate::postgres::schema::Schema;
use crate::worker::{Worker, WorkerConfig};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Sender {
    fn send<'connection>(&self, executor: impl PgExecutor<'connection>, job: &NewJob) -> impl Future<Output = Result<Uuid, JobsError>> + Send;
}

pub trait Receiver {
    fn worker(&self, config: WorkerConfig) -> impl Future<Output = Result<Worker, JobsError>> + Send;
}

pub trait Subscriber {
    fn subscribe(&self, worker: &str, from: InitialPosition, config: WorkerConfig) -> impl Future<Output = Result<Worker, JobsError>> + Send;
}

macro_rules! senders {
    ($($connection:ty),+) => {$(
        impl Sender for $connection {
            async fn send<'connection>(&self, executor: impl PgExecutor<'connection>, job: &NewJob) -> Result<Uuid, JobsError> { Schema::default().send(executor, &self.name, job).await }
        }
    )+};
}

macro_rules! receivers {
    ($($connection:ty),+) => {$(
        impl Receiver for $connection {
            async fn worker(&self, config: WorkerConfig) -> Result<Worker, JobsError> { Ok(connect(&self.url, &self.pool_url).await?.queue(self.name.clone(), config)) }
        }
    )+};
}

senders!(Queue, QueueSender, Stream);
receivers!(Queue, QueueReceiver);

impl Subscriber for Stream {
    async fn subscribe(&self, worker: &str, from: InitialPosition, config: WorkerConfig) -> Result<Worker, JobsError> {
        Ok(connect(&self.url, &self.pool_url).await?.stream(self.name.clone(), format!("{}/{worker}", self.app), from, config))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn connect(direct: &Secret, pooled: &Secret) -> Result<Postgres, JobsError> {
    let direct = direct.parse()?;
    Ok(Postgres::connect_with(pooled.parse()?).await?.with_notifications(direct))
}
