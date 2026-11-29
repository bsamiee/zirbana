use serde::Deserialize;
use serde_json::Deserializer;
use serde_path_to_error::Track;
use tokio::time::error::Elapsed;
use zirbana_worker::{MemoryQueue, Opened, Polling, Worker, WorkerError};

// --- [CONSTANTS] -----------------------------------------------------------------------

const LEASE: Polling = Polling { lease: true };

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Worker(#[from] WorkerError),
    #[error(transparent)]
    Elapsed(#[from] Elapsed),
    #[error("setup: the poll handed no work")]
    Unworked,
    #[cfg(feature = "postgres")]
    #[error("setup: `{opening}` opened a PostgreSQL worker")]
    Postgres { opening: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decoded<'message, T>(message: &'message str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'message> {
    let (mut json, mut track) = (Deserializer::from_str(message), Track::new());
    let read = T::deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track)).and_then(|value| json.end().map(|()| value));
    read.map_err(|source| serde_path_to_error::Error::new(track.path(), source))
}

fn memory(opening: &str) -> Result<(Worker, MemoryQueue), Failure> {
    match Worker::open(decoded(opening)?)? {
        Opened::Memory(worker, queue) => Ok((worker, queue)),
        #[cfg(feature = "postgres")]
        Opened::Postgres(_) => Err(Failure::Postgres { opening: opening.to_owned() }),
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod decisions;
mod memory;
mod messages;
mod task;
