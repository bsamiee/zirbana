use core::assert_matches;
use core::error::Error;
use core::time::Duration;

use tokio::runtime::Builder;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant};
use zirbana_worker::{Outcome, Poll, Reason, Worker, WorkerError};

use crate::decoded;

// --- [CONSTANTS] -----------------------------------------------------------------------

const BARE: &str = r#"{"source":{"queue":{"store":"memory"}}}"#;

const EMPTY: &str = r#"{"payload":{}}"#;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Work { id: String, attempt: u32 },
    Cancel { id: String, reason: Reason },
    Shutdown,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn seen(poll: &Poll) -> Seen {
    match poll {
        Poll::Work(envelope) => Seen::Work { id: envelope.id.clone(), attempt: envelope.attempt.get() },
        Poll::Cancel { id, reason } => Seen::Cancel { id: id.clone(), reason: *reason },
        Poll::Shutdown => Seen::Shutdown,
    }
}

async fn polled(worker: &Worker, lease: bool, start: Instant) -> Result<Result<(Poll, Duration), WorkerError>, Elapsed> {
    time::timeout(Duration::from_hours(1), worker.poll(lease)).await.map(|answer| answer.map(|poll| (poll, start.elapsed())))
}

async fn read(worker: &Worker, lease: bool, start: Instant) -> Result<Result<(Seen, Duration), WorkerError>, Elapsed> {
    polled(worker, lease, start).await.map(|answer| answer.map(|(poll, at)| (seen(&poll), at)))
}

// --- [LEASES] --------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn open_poll_that_leases_nothing_takes_no_work_and_hears_a_timeout_at_its_instant() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let worker = Worker::open(&decoded(r#"{"source":{"queue":{"store":"memory"}},"timeout":"130s"}"#)?)?;
    let running = worker.send(decoded(r#"{"payload":{"n":1}}"#)?).await?;
    assert_eq!(read(&worker, true, start).await??, (Seen::Work { id: running.clone(), attempt: 1 }, Duration::ZERO), "setup: one piece runs");
    let waiting = worker.send(decoded(r#"{"payload":{"n":2}}"#)?).await?;
    let cancel = Seen::Cancel { id: running, reason: Reason::Timeout };
    assert_eq!(read(&worker, false, start).await??, (cancel, Duration::from_secs(130)), "the open poll, message {waiting} waiting");
    assert_eq!(read(&worker, true, start).await??, (Seen::Work { id: waiting, attempt: 1 }, Duration::from_secs(130)), "a poll that leases, at the cancel");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cancel_that_fell_due_while_no_poll_was_open_reaches_the_next_poll_once() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let worker = Worker::open(&decoded(r#"{"source":{"queue":{"store":"memory"}},"timeout":"10s"}"#)?)?;
    let id = worker.send(decoded(EMPTY)?).await?;
    assert_eq!(read(&worker, true, start).await??, (Seen::Work { id: id.clone(), attempt: 1 }, Duration::ZERO), "setup: the message is held");
    time::sleep(Duration::from_secs(20)).await;
    assert_eq!(read(&worker, false, start).await??, (Seen::Cancel { id, reason: Reason::Timeout }, Duration::from_secs(20)), "the first poll, 10 s past the timeout");
    assert_matches!(read(&worker, false, start).await, Err(Elapsed { .. }), "a second poll that leases nothing");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn idle_poll_takes_a_send_at_the_instant_it_is_made_and_delayed_work_as_its_delay_ends() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let worker = Worker::open(&decoded(BARE)?)?;
    let delayed = worker.send(decoded(r#"{"payload":{},"delay":"10s"}"#)?).await?;
    let message = decoded(EMPTY)?;
    let sending = async {
        time::sleep(Duration::from_millis(2500)).await;
        worker.send(message).await
    };
    let (got, sent) = tokio::join!(read(&worker, true, start), sending);
    assert_eq!(got??, (Seen::Work { id: sent?, attempt: 1 }, Duration::from_millis(2500)), "a send 2.5 s into an idle poll");
    assert_eq!(read(&worker, true, start).await??, (Seen::Work { id: delayed, attempt: 1 }, Duration::from_secs(10)), "the work sent with a delay of 10 s");
    Ok(())
}

// --- [DROPPED_POLLS] -------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn poll_dropped_before_its_answer_leases_nothing_and_one_dropped_after_hands_its_work_to_the_next_poll() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let worker = Worker::open(&decoded(r#"{"source":{"queue":{"store":"memory"}},"timeout":"10s"}"#)?)?;
    let id = worker.send(decoded(EMPTY)?).await?;
    assert_matches!(time::timeout(Duration::ZERO, worker.poll(true)).await, Err(Elapsed { .. }), "setup: a poll dropped once it was asked");
    time::sleep(Duration::from_secs(5)).await;
    let mut unread = Box::pin(worker.poll(true));
    assert_matches!(time::timeout(Duration::ZERO, unread.as_mut()).await, Err(Elapsed { .. }), "setup: a poll asked at 5 s");
    time::sleep(Duration::from_secs(1)).await;
    drop(unread);
    assert_eq!(read(&worker, true, start).await??, (Seen::Work { id: id.clone(), attempt: 1 }, Duration::from_secs(6)), "the poll after one answered at 5 s and dropped unread");
    assert_eq!(read(&worker, false, start).await??, (Seen::Cancel { id, reason: Reason::Timeout }, Duration::from_secs(15)), "10 s after the lease of the poll at 5 s");
    Ok(())
}

// --- [SHUTDOWN] ------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn shutdown_cancels_running_work_at_its_grace_end_and_answers_every_later_ask_as_ended() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let worker = Worker::open(&decoded(BARE)?)?;
    worker.send(decoded(EMPTY)?).await?;
    let (Poll::Work(work), _) = polled(&worker, true, start).await?? else { return Err("setup: no work".into()) };
    let asked = decoded(r#"{"grace":"5s"}"#)?;
    let asking = async {
        time::sleep(Duration::from_secs(1)).await;
        worker.shutdown(asked);
    };
    let (cancel, ()) = tokio::join!(read(&worker, false, start), asking);
    assert_eq!(cancel??, (Seen::Cancel { id: work.id.clone(), reason: Reason::Shutdown }, Duration::from_secs(6)), "the open poll, asked at 1 s for a grace of 5 s");
    assert_eq!(read(&worker, true, start).await??, (Seen::Shutdown, Duration::from_secs(6)), "the poll after the cancel");
    assert_eq!(read(&worker, true, start).await??, (Seen::Shutdown, Duration::from_secs(6)), "a poll once the task ended");
    assert_matches!(worker.complete(work.id, work.delivery, Outcome::Completed).await, Ok(()), "a completion of the cancelled work");
    assert_matches!(worker.send(decoded(EMPTY)?).await, Err(WorkerError::Ended), "a send once the task ended");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn work_completed_inside_a_grace_ends_the_open_poll_at_its_completion() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let worker = Worker::open(&decoded(BARE)?)?;
    worker.send(decoded(EMPTY)?).await?;
    let (Poll::Work(work), _) = polled(&worker, true, start).await?? else { return Err("setup: no work".into()) };
    worker.shutdown(decoded(r#"{"grace":"30s"}"#)?);
    let completing = async {
        time::sleep(Duration::from_secs(5)).await;
        worker.complete(work.id, work.delivery, Outcome::Completed).await
    };
    let (ended, completed) = tokio::join!(read(&worker, false, start), completing);
    completed?;
    assert_eq!(ended??, (Seen::Shutdown, Duration::from_secs(5)), "the open poll, its work completed 5 s into a grace of 30 s");
    Ok(())
}

// --- [RUNTIMES] ------------------------------------------------------------------------

#[test]
fn worker_opened_outside_every_runtime_runs_on_the_cores_own() -> Result<(), Box<dyn Error>> {
    let (worker, message) = (Worker::open(&decoded(BARE)?)?, decoded(EMPTY)?);
    let awaiting = Builder::new_current_thread().build()?;
    let (id, got) = awaiting.block_on(async { Ok::<_, WorkerError>((worker.send(message).await?, worker.poll(true).await?)) })?;
    assert_eq!(seen(&got), Seen::Work { id, attempt: 1 }, "a send and a poll of a worker opened with no runtime current");
    Ok(())
}

#[test]
fn worker_whose_runtime_shut_down_answers_its_poll_with_the_end_of_its_task() -> Result<(), Box<dyn Error>> {
    let (opened, opening) = (Builder::new_current_thread().enable_all().build()?, decoded(BARE)?);
    let worker = {
        let _entered = opened.enter();
        Worker::open(&opening)?
    };
    drop(opened);
    let awaiting = Builder::new_current_thread().build()?;
    assert_matches!(awaiting.block_on(worker.poll(true)), Err(WorkerError::Task { source }) if source.is_cancelled(), "a poll once the runtime holding its task shut down");
    Ok(())
}

// --- [STORES] --------------------------------------------------------------------------

#[cfg(feature = "postgres")]
#[tokio::test(start_paused = true)]
async fn worker_on_the_postgresql_store_refuses_a_send_by_name() -> Result<(), Box<dyn Error>> {
    let worker = Worker::open(&decoded(r#"{"source":{"queue":{"store":"postgres","url":"postgres://127.0.0.1:1/none","name":"uploads"}}}"#)?)?;
    assert_matches!(worker.send(decoded(EMPTY)?).await, Err(WorkerError::Shared), "a send through the worker");
    Ok(())
}

#[cfg(not(feature = "postgres"))]
#[test]
fn worker_on_the_postgresql_store_is_refused_where_the_build_leaves_it_out() -> Result<(), Box<dyn Error>> {
    let opened = Worker::open(&decoded(r#"{"source":{"queue":{"store":"postgres","url":"postgres://127.0.0.1:1/none","name":"uploads"}}}"#)?);
    assert_matches!(opened, Err(WorkerError::Unbuilt), "a build with no `postgres` feature");
    Ok(())
}
