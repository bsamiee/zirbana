use std::collections::btree_map::{BTreeMap, Entry};
use std::sync::{Arc, nonpoison::Mutex};

use serde::de::DeserializeOwned;
use serde_json::Value;
use sqlx::PgExecutor;
use uuid::Uuid;
use zirbana_resources::{Channel, Message, Queue, QueueReceiver, QueueSender, Stream};

use crate::delivery::Delivery;
use crate::errors::JobsError;
use crate::job::{InitialPosition, NewJob};
use crate::message::MessageSchema;
use crate::worker::{Worker, WorkerConfig};
use crate::{postgres::Postgres, postgres::schema::Schema};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Sender<M> {
    fn send<'connection>(&self, executor: impl PgExecutor<'connection>, job: &NewJob<M>) -> impl Future<Output = Result<Uuid, JobsError>> + Send;
}

pub trait Receiver {
    fn worker(&self, config: WorkerConfig) -> impl Future<Output = Result<Worker, JobsError>> + Send;
}

pub trait Subscriber {
    fn subscribe(&self, worker: &str, from: InitialPosition, config: WorkerConfig) -> impl Future<Output = Result<Worker, JobsError>> + Send;
}

pub trait Decoder {
    type Message;

    fn decode(&self, delivery: &Delivery) -> Result<Self::Message, JobsError>;
}

impl<C, M: Message + DeserializeOwned> Decoder for Channel<C, M> {
    type Message = M;

    fn decode(&self, delivery: &Delivery) -> Result<M, JobsError> { Ok(delivery.envelope().decode()?) }
}

impl<C: Sender<M> + Sync, M: Message> Sender<M> for Channel<C, M> {
    async fn send<'connection>(&self, executor: impl PgExecutor<'connection>, job: &NewJob<M>) -> Result<Uuid, JobsError> {
        schema::<M>()?.check(&job.payload)?;
        C::send(self, executor, job).await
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
    ($($connection:ty),+) => {$(
        impl<M> Sender<M> for $connection {
            async fn send<'connection>(&self, executor: impl PgExecutor<'connection>, job: &NewJob<M>) -> Result<Uuid, JobsError> { Schema::default().send(executor, &self.name, job).await }
        }
    )+};
}

senders!(Queue, QueueSender, Stream);

macro_rules! receivers {
    ($($connection:ty),+) => {$(
        impl Receiver for $connection {
            async fn worker(&self, config: WorkerConfig) -> Result<Worker, JobsError> { Ok(Postgres::open(self.url.parse()?, self.pool_url.parse()?).await?.queue(self.name.clone(), config)) }
        }
    )+};
}

receivers!(Queue, QueueReceiver);

impl Subscriber for Stream {
    async fn subscribe(&self, worker: &str, from: InitialPosition, config: WorkerConfig) -> Result<Worker, JobsError> {
        Ok(Postgres::open(self.url.parse()?, self.pool_url.parse()?).await?.stream(self.name.clone(), format!("{}/{worker}", self.app), from, config))
    }
}

fn schema<M: Message>() -> Result<MessageSchema, JobsError> {
    static COMPILED: Mutex<BTreeMap<&str, MessageSchema>> = Mutex::new(BTreeMap::new());
    match COMPILED.lock().entry(M::SCHEMA) {
        Entry::Occupied(schema) => Ok(schema.get().clone()),
        Entry::Vacant(place) => Ok(place.insert(MessageSchema::try_from(M::SCHEMA.parse::<Value>()?).map_err(Arc::new)?).clone()),
    }
}
