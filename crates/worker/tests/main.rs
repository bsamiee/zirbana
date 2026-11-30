use core::future;

use serde::Deserialize;
use serde_json::Deserializer;
use serde_path_to_error::Track;
use zirbana_worker::{Envelope, MemoryQueue, Opened, Send, Worker, WorkerError};

use crate::cases::{Failed, Opening, Store};

// --- [MODELS] --------------------------------------------------------------------------

struct Memory;

impl Store for MemoryQueue {
    async fn send(&self, send: Send) -> Result<String, WorkerError> { Self::send(self, send).await }

    async fn dead(&self) -> Result<Vec<Envelope>, WorkerError> { Self::dead(self).await }
}

impl Opening for Memory {
    type Store = MemoryQueue;

    const QUEUE: &str = "memory";

    fn opened(&self, fields: &str) -> impl Future<Output = Result<(Worker, MemoryQueue), Failed>> { future::ready(memory(fields)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn memory(fields: &str) -> Result<(Worker, MemoryQueue), Failed> {
    match Worker::open(decoded(&format!(r#"{{"source":{{"queue":{{"store":"memory"}}}}{fields}}}"#))?)? {
        Opened::Memory(worker, queue) => Ok((worker, queue)),
        #[cfg(feature = "postgres")]
        Opened::Postgres(_) => Err(Failed::Setup { reason: "a memory opening opened a PostgreSQL worker" }),
    }
}

fn decoded<'message, T>(message: &'message str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'message> {
    let (mut json, mut track) = (Deserializer::from_str(message), Track::new());
    let read = T::deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track)).and_then(|value| json.end().map(|()| value));
    read.map_err(|source| serde_path_to_error::Error::new(track.path(), source))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod cases;
mod memory;
mod messages;
mod schedule;
