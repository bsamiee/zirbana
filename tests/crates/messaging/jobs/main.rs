#![feature(default_field_values, exit_status_error)]

use core::{error::Error, num::NonZero, time::Duration};

use tokio::time::timeout;
use uuid::Uuid;
use zirbana_jobs::{Delivery, IntoOutcome, MemoryQueue, NewJob, PositiveDuration, RetryPolicy, Worker, WorkerConfig};

// --- [MODULES] -------------------------------------------------------------------------

mod bindings;
mod delivery;
mod homes;
mod host;
mod message;
mod metrics;
mod reconnection;
mod restoration;
mod schedule;
mod store;
mod worker;
mod workflow;

// --- [VALUES] --------------------------------------------------------------------------

const ONE_SLOT: NonZero<u16> = NonZero::<u16>::MIN;
const GRACE: Duration = Duration::from_secs(4);
const LEASE: Duration = Duration::from_secs(10);

// --- [OPERATIONS] ----------------------------------------------------------------------

fn seconds(count: u64) -> PositiveDuration { PositiveDuration::new(Duration::from_secs(count)).unwrap_or(PositiveDuration::MAX) }

async fn settle<R: IntoOutcome>(worker: Worker, attempts: u64, process: impl AsyncFn(Delivery<'_>) -> R) -> Result<(), Box<dyn Error>> {
    let mut activity = worker.activity();
    let settled = async { drop(activity.wait_for(|activity| activity.settled >= attempts).await) };
    Ok(timeout(Duration::from_mins(5), worker.run(ONE_SLOT, settled, process)).await??)
}

fn decode<'text, T: serde::Deserialize<'text>>(text: &'text str) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text))
}

fn worker_config() -> WorkerConfig {
    let retry = RetryPolicy { attempts: const { NonZero::new(4).unwrap() }, cap: seconds(2), ..RetryPolicy::default() };
    WorkerConfig { lease: seconds(LEASE.as_secs()), grace_period: seconds(GRACE.as_secs()), retry, ..WorkerConfig::default() }
}

fn queued_job() -> Result<(MemoryQueue, Uuid), serde_json::Error> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let id = queue.send(NewJob::new(&1)?);
    Ok((queue, id))
}
