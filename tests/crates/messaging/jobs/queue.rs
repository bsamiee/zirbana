use core::error::Error;

use proptest::{prelude::ProptestConfig, property_test};
use zirbana_faults::block_on_paused;
use zirbana_jobs::{MemoryQueue, PositiveDuration};
use zirbana_jobs_tests::{History, RETENTION, schedules::replicas_send_missed_times_once, versions::runs_stay_with_their_version_while_one_of_its_workers_lives};

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig { max_shrink_iters: 1_024, ..ProptestConfig::with_cases(1_024) })]
fn a_queue_in_memory_ends_each_job_once(#[strategy = History::drawn()] history: History) { block_on_paused(history.ends_each_job_once(&MemoryQueue::new(RETENTION)))??; }

#[tokio::test(start_paused = true)]
async fn replicas_send_each_missed_time_once() -> Result<(), Box<dyn Error>> { replicas_send_missed_times_once(&MemoryQueue::new(PositiveDuration::week())).await }

#[tokio::test(start_paused = true)]
async fn started_runs_stay_with_their_version_and_new_jobs_go_to_any_worker() -> Result<(), Box<dyn Error>> {
    runs_stay_with_their_version_while_one_of_its_workers_lives(&MemoryQueue::new(PositiveDuration::week())).await
}
