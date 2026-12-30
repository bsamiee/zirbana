#![feature(default_field_values, exit_status_error)]

use core::{num::NonZero, time::Duration};

use uuid::Uuid;
use zirbana_jobs::{MemoryQueue, NewJob, PositiveDuration, RetryPolicy, WorkerConfig};

// --- [MODULES] -------------------------------------------------------------------------

mod bindings;
mod homes;
mod host;
mod message;
mod metrics;
mod moves;
mod queue;
mod reconnection;
mod resources;
mod restoration;
mod schedule;
mod worker;
mod workflow;

// --- [FIXTURES] ------------------------------------------------------------------------

const ONE_SLOT: NonZero<u16> = NonZero::<u16>::MIN;
const GRACE: Duration = Duration::from_secs(4);
const LEASE: Duration = Duration::from_secs(10);

fn seconds(count: u64) -> PositiveDuration { PositiveDuration::new(Duration::from_secs(count)).unwrap_or(PositiveDuration::MAX) }

fn worker_config() -> WorkerConfig {
    let retry = RetryPolicy { attempts: const { NonZero::new(4).unwrap() }, cap: seconds(2), ..RetryPolicy::default() };
    WorkerConfig { lease: seconds(LEASE.as_secs()), grace_period: seconds(GRACE.as_secs()), retry, ..WorkerConfig::default() }
}

fn queued_job() -> Result<(MemoryQueue, Uuid), serde_json::Error> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let id = queue.send(NewJob::new(&1)?);
    Ok((queue, id))
}

fn decode<'text, T: serde::Deserialize<'text>>(text: &'text str) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text))
}
