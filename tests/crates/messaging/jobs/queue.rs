use core::num::NonZero;

use proptest::{prelude::ProptestConfig, property_test};
use rstest::rstest;
use tokio::time::advance;
use zirbana_faults::paused;
use zirbana_jobs::{DeadLetterFilter, MemoryQueue, MissedTimes, NewJob, Outcome, PositiveDuration, Replay};
use zirbana_jobs_tests::{Command, Failed, commands, follows, schedules::replicas_send_missed_times_once, versions::an_older_version_finishes_its_runs_and_takes_no_new_job, work};

use crate::{seconds, worker_config};

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig { max_shrink_iters: 1_024, ..ProptestConfig::with_cases(1_024) })]
fn memory_queue_follows_the_delivery_model(#[strategy = commands()] commands: Vec<Command>) { paused(follows(&MemoryQueue::new(PositiveDuration::MAX), &commands))??; }

#[tokio::test(start_paused = true)]
async fn replay_starts_a_fresh_key_window_when_the_job_ends_again() -> Result<(), Failed> {
    let (queue, window) = (MemoryQueue::new(seconds(4)), seconds(10));
    let order = NewJob::new(&7)?.with_key("order-7".to_owned()).with_key_retention(window);
    let id = queue.send(order.clone());
    let worker = queue.worker(worker_config());
    let finish = async |outcome| {
        let job = work(&worker).await?;
        assert_eq!(job.lease.id, id);
        Ok::<_, Failed>(worker.complete(job.lease.completion(outcome)).await?)
    };
    finish(Outcome::Failed { reason: None }).await?;
    advance(window.get() / 2).await;
    let letters = queue.dead_letters(DeadLetterFilter { limit: NonZero::<u16>::MIN, key: order.key.clone(), .. });
    let [letter] = letters.as_array().ok_or_else(|| Failed::Unlike(format!("expected a failed order, got {letters:?}")))?;
    assert_eq!(queue.replay(id, letter.finished), Replay::Queued);
    finish(Outcome::Completed).await?;
    advance(window.get() / 2).await;
    assert_eq!(queue.send(order.clone()), id, "the original expiry cannot remove the renewed claim");
    advance(window.get() / 2).await;
    assert_ne!(queue.send(order), id, "sending a duplicate did not extend the window");
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn replicas_send_each_missed_time_once(#[values(MissedTimes::All, MissedTimes::Newest, MissedTimes::Skip)] missed: MissedTimes) -> Result<(), Failed> {
    replicas_send_missed_times_once(&MemoryQueue::new(PositiveDuration::week()), missed).await
}

#[tokio::test(start_paused = true)]
async fn older_workers_finish_started_jobs_and_leave_new_jobs_to_newer_workers() -> Result<(), Failed> {
    an_older_version_finishes_its_runs_and_takes_no_new_job(&MemoryQueue::new(PositiveDuration::week())).await
}
