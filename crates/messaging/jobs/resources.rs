use core::future::ready;
use std::collections::btree_map::{BTreeMap, Entry};
use std::sync::{Arc, nonpoison::Mutex};

use futures::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sqlx::PgExecutor;
use uuid::Uuid;
use zirbana_resources::{Channel, Message, ORIGIN, Origin, Queue, QueueReceiver, QueueSender, Stream};

use crate::configuration::{WorkerConfig, WorkerOrigin};
use crate::errors::JobsError;
use crate::job::{InitialPosition, Jobs, NewJob, Records};
use crate::message::MessageSchema;
use crate::worker::{Worker, delivery::Steps};
use crate::{postgres::Postgres, postgres::schema::Schema};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Sender<M> {
    type Kind;

    fn send<'sending, 'connection: 'sending>(&'sending self, executor: impl PgExecutor<'connection> + 'sending, job: &'sending NewJob<M, Self::Kind>) -> BoxFuture<'sending, Result<Uuid, JobsError>>;
}

pub trait Receiver {
    fn worker(&self, config: WorkerConfig) -> impl Future<Output = Result<Worker, JobsError>> + Send;
}

pub trait Subscriber {
    fn subscribe(&self, worker: &str, from: InitialPosition, config: WorkerConfig) -> impl Future<Output = Result<Worker, JobsError>> + Send;
}

pub trait Decoder {
    type Message;

    fn decode(&self, delivery: &Steps) -> Result<Self::Message, JobsError>;
}

impl<C, M: Message + DeserializeOwned> Decoder for Channel<C, M> {
    type Message = M;

    fn decode(&self, delivery: &Steps) -> Result<M, JobsError> { Ok(delivery.envelope().decode()?) }
}

impl<C: Sender<M> + Sync, M: Message> Sender<M> for Channel<C, M> {
    type Kind = C::Kind;

    fn send<'sending, 'connection: 'sending>(&'sending self, executor: impl PgExecutor<'connection> + 'sending, job: &'sending NewJob<M, C::Kind>) -> BoxFuture<'sending, Result<Uuid, JobsError>> {
        match schema::<M>().and_then(|schema| Ok(schema.check(&job.payload)?)) {
            Ok(()) => C::send(self, executor, job),
            Err(refusal) => Box::pin(ready(Err(refusal))),
        }
    }
}

impl<C: Receiver + Sync, M: Message> Receiver for Channel<C, M> {
    async fn worker(&self, config: WorkerConfig) -> Result<Worker, JobsError> { C::worker(self, WorkerConfig { message: Some(schema::<M>()?), ..config }).await }
}

impl<C: Subscriber + Sync, M: Message> Subscriber for Channel<C, M> {
    async fn subscribe(&self, worker: &str, from: InitialPosition, config: WorkerConfig) -> Result<Worker, JobsError> {
        C::subscribe(self, worker, from, WorkerConfig { message: Some(schema::<M>()?), ..config }).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! senders {
    ($($connection:ty: $select:ident, $kind:ty);+) => {$(
        impl<M> Sender<M> for $connection {
            type Kind = $kind;

            fn send<'sending, 'connection: 'sending>(&'sending self, executor: impl PgExecutor<'connection> + 'sending, job: &'sending NewJob<M, $kind>) -> BoxFuture<'sending, Result<Uuid,
                JobsError>> {
                Box::pin(async move { Schema::default().$select(&self.name).typed().send(executor, job).await })
            }
        }
    )+};
}

senders!(Queue: queue, Jobs; QueueSender: queue, Jobs; Stream: stream, Records);

macro_rules! receivers {
    ($($connection:ty),+) => {$(
        impl Receiver for $connection {
            async fn worker(&self, config: WorkerConfig) -> Result<Worker, JobsError> {
                Ok(Postgres::open(self.url.parse()?, self.pool_url.parse()?).await?.queue(self.name.clone(), with_origin(config)))
            }
        }
    )+};
}

receivers!(Queue, QueueReceiver);

impl Subscriber for Stream {
    async fn subscribe(&self, worker: &str, from: InitialPosition, config: WorkerConfig) -> Result<Worker, JobsError> {
        Ok(Postgres::open(self.url.parse()?, self.pool_url.parse()?).await?.stream(self.name.clone(), format!("{}/{worker}", self.app), from, with_origin(config)))
    }
}

fn with_origin(config: WorkerConfig) -> WorkerConfig {
    let (origin, replica) = ORIGIN.read().ok().map(|Origin { process, release, replica }| (WorkerOrigin { process, release }, replica)).unzip();
    WorkerConfig { origin: config.origin.or(origin), replica: config.replica.or(replica.flatten()), ..config }
}

fn schema<M: Message>() -> Result<MessageSchema, JobsError> {
    static COMPILED: Mutex<BTreeMap<&str, MessageSchema>> = Mutex::new(BTreeMap::new());
    match COMPILED.lock().entry(M::SCHEMA) {
        Entry::Occupied(schema) => Ok(schema.get().clone()),
        Entry::Vacant(place) => Ok(place.insert(MessageSchema::try_from(M::SCHEMA.parse::<Value>()?).map_err(Arc::new)?).clone()),
    }
}
