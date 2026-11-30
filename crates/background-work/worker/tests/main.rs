use core::future;

use zirbana_worker::{Envelope, MemoryQueue, Opened, Send, Worker, WorkerError};

use crate::cases::{Failed, Opening, Store, decoded};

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

// --- [COMPOSITION] ---------------------------------------------------------------------

mod cases;
mod memory;
mod messages;
mod schedule;
