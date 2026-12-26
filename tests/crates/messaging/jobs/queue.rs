use proptest::{prelude::ProptestConfig, property_test};
use rstest::rstest;
use zirbana_faults::paused;
use zirbana_jobs::{MemoryQueue, MissedTimes, PositiveDuration};
use zirbana_jobs_tests::{Command, Failed, commands, follows, schedules::replicas_send_missed_times_once, versions::an_older_version_finishes_its_runs_and_takes_no_new_job};

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig { max_shrink_iters: 1_024, ..ProptestConfig::with_cases(1_024) })]
fn memory_queue_follows_the_delivery_model(#[strategy = commands()] commands: Vec<Command>) { paused(follows(&MemoryQueue::new(PositiveDuration::MAX), &commands))??; }

#[rstest]
#[tokio::test(start_paused = true)]
async fn replicas_send_each_missed_time_once(#[values(MissedTimes::All, MissedTimes::Newest, MissedTimes::Skip)] missed: MissedTimes) -> Result<(), Failed> {
    replicas_send_missed_times_once(&MemoryQueue::new(PositiveDuration::week()), missed).await
}

#[tokio::test(start_paused = true)]
async fn older_workers_finish_started_jobs_and_leave_new_jobs_to_newer_workers() -> Result<(), Failed> {
    an_older_version_finishes_its_runs_and_takes_no_new_job(&MemoryQueue::new(PositiveDuration::week())).await
}
