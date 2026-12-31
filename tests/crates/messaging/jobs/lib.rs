#![doc = include_str!("misuse.md")]

use core::time::Duration;

use tokio::time::timeout;
use zirbana_jobs::{Delivery, JobsError, Worker};

// --- [MODULES] -------------------------------------------------------------------------

pub mod postgres;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn work(worker: &Worker) -> Result<Delivery<'static>, JobsError> {
    let polled = timeout(Duration::from_secs(60), worker.poll(1)).await.map_err(|_late| JobsError::UnsupportedOperation { operation: "hand a job over within a minute" });
    polled??.ok_or(JobsError::UnsupportedOperation { operation: "hand a job over once its worker ended" })
}
