//! The task of the core each opened worker runs, over the memory store on a paused clock: the poll a binding keeps open hears a cancel, a
//! shutdown, and work at the instant each falls due, with no poll of its own, and takes work only where it leases (decisions 97, 305, 321,
//! and 639).
//!
//! Each wait is bounded by an hour, past every instant a test names, so a poll nothing answers ends at once on the paused clock.

use core::assert_matches;
use core::error::Error;
use core::time::Duration;

use serde::de::DeserializeOwned;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant};
use zirbana_worker::{Outcome, Poll, Reason, Worker, WorkerError};

/// `text` decoded as `T`, a refusal naming the path of the field it refuses.
fn decoded<T>(text: &str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: DeserializeOwned {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text))
}

/// What a binding reads of one poll result: work by its id and attempt, a cancel by its id and reason, or the shutdown.
#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Work { id: String, attempt: u32 },
    Cancel { id: String, reason: Reason },
    Shutdown,
}

/// The poll as a binding reads it.
fn seen(poll: &Poll) -> Seen {
    match poll {
        Poll::Work(envelope) => Seen::Work { id: envelope.id.clone(), attempt: envelope.attempt.get() },
        Poll::Cancel { id, reason } => Seen::Cancel { id: id.clone(), reason: *reason },
        Poll::Shutdown => Seen::Shutdown,
    }
}

/// The answer of one poll that may `lease` and the time from `start` it came at, which an hour of no answer ends.
async fn polled(worker: &Worker, lease: bool, start: Instant) -> Result<Result<(Poll, Duration), WorkerError>, Elapsed> {
    time::timeout(Duration::from_hours(1), worker.poll(lease)).await.map(|answer| answer.map(|poll| (poll, start.elapsed())))
}

/// What a binding reads of one poll that may `lease` and the time from `start` it came at, which an hour of no answer ends.
async fn read(worker: &Worker, lease: bool, start: Instant) -> Result<Result<(Seen, Duration), WorkerError>, Elapsed> {
    polled(worker, lease, start).await.map(|answer| answer.map(|(poll, at)| (seen(&poll), at)))
}

/// The opening message of a worker on the memory store that states no `timeout` and no `retry`.
const BARE: &str = r#"{"source":{"store":"memory"}}"#;

#[tokio::test(start_paused = true)]
async fn open_poll_that_leases_nothing_takes_no_work_and_hears_a_timeout_at_its_instant() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let worker = Worker::open(decoded(r#"{"source":{"store":"memory"},"timeout":"130s"}"#)?)?;
    let running = worker.send(decoded(r#"{"payload":{"n":1}}"#)?).await?;
    assert_eq!(read(&worker, true, start).await??, (Seen::Work { id: running.clone(), attempt: 1 }, Duration::ZERO), "setup: one piece runs");
    let waiting = worker.send(decoded(r#"{"payload":{"n":2}}"#)?).await?;
    // Every slot is busy, so the one poll a binding keeps open leases nothing, past the 30 s of the lease and each renewal
    let cancel = Seen::Cancel { id: running.clone(), reason: Reason::Timeout };
    assert_eq!(read(&worker, false, start).await??, (cancel, Duration::from_secs(130)), "the open poll, message {waiting} waiting");
    assert_eq!(read(&worker, true, start).await??, (Seen::Work { id: waiting, attempt: 1 }, Duration::from_secs(130)), "a poll that leases, at the cancel");
    // Renewed at 15 s to 120 s, the last before its timeout, its lease ends at 150 s, between renewals of the work read at 130 s, when the
    // next poll that leases takes it again
    assert_eq!(read(&worker, true, start).await??, (Seen::Work { id: running, attempt: 2 }, Duration::from_secs(150)), "the poll after, as its lease ends");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cancel_that_fell_due_while_no_poll_was_open_reaches_the_next_poll_once() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let worker = Worker::open(decoded(r#"{"source":{"store":"memory"},"timeout":"10s"}"#)?)?;
    let id = worker.send(decoded(r#"{"payload":{}}"#)?).await?;
    assert_eq!(read(&worker, true, start).await??, (Seen::Work { id: id.clone(), attempt: 1 }, Duration::ZERO), "setup: the message is held");
    time::sleep(Duration::from_secs(20)).await;
    assert_eq!(read(&worker, false, start).await??, (Seen::Cancel { id, reason: Reason::Timeout }, Duration::from_secs(20)), "the first poll, 10 s past the timeout");
    assert_matches!(read(&worker, false, start).await, Err(Elapsed { .. }), "a second poll that leases nothing");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn idle_poll_takes_a_send_at_the_instant_it_is_made() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let worker = Worker::open(decoded(BARE)?)?;
    let message = decoded(r#"{"payload":{}}"#)?;
    let sending = async {
        time::sleep(Duration::from_millis(2500)).await;
        worker.send(message).await
    };
    let (got, sent) = tokio::join!(read(&worker, true, start), sending);
    assert_eq!(got??, (Seen::Work { id: sent?, attempt: 1 }, Duration::from_millis(2500)), "a send 2.5 s into an idle poll, inside a second");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn idle_poll_takes_delayed_work_as_its_delay_ends() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let worker = Worker::open(decoded(BARE)?)?;
    let id = worker.send(decoded(r#"{"payload":{},"delay":"10s"}"#)?).await?;
    assert_eq!(read(&worker, true, start).await??, (Seen::Work { id, attempt: 1 }, Duration::from_secs(10)), "a poll open from the send");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn shutdown_reaches_the_open_poll_at_its_grace_end_and_every_poll_after() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let worker = Worker::open(decoded(BARE)?)?;
    let running = worker.send(decoded(r#"{"payload":{}}"#)?).await?;
    assert_eq!(read(&worker, true, start).await??, (Seen::Work { id: running.clone(), attempt: 1 }, Duration::ZERO), "setup: one piece runs");
    let asked = decoded(r#"{"grace":"5s"}"#)?;
    let asking = async {
        time::sleep(Duration::from_secs(1)).await;
        worker.shutdown(asked);
    };
    let (cancel, ()) = tokio::join!(read(&worker, false, start), asking);
    assert_eq!(cancel??, (Seen::Cancel { id: running, reason: Reason::Shutdown }, Duration::from_secs(6)), "the open poll, asked at 1 s for a grace of 5 s");
    assert_eq!(read(&worker, true, start).await??, (Seen::Shutdown, Duration::from_secs(6)), "the poll after the cancel");
    assert_eq!(read(&worker, true, start).await??, (Seen::Shutdown, Duration::from_secs(6)), "a poll once the task ended");
    assert_matches!(worker.send(decoded(r#"{"payload":{}}"#)?).await, Err(WorkerError::Ended), "a send once the task ended");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn work_completed_inside_a_grace_ends_the_open_poll_at_its_completion() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let worker = Worker::open(decoded(BARE)?)?;
    worker.send(decoded(r#"{"payload":{}}"#)?).await?;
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

/// A poll dropped before its task read it leases nothing, so the work's `timeout` runs from the poll that took it.
#[tokio::test(start_paused = true)]
async fn poll_dropped_before_its_answer_leases_nothing_and_the_next_poll_holds_a_whole_timeout() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let worker = Worker::open(decoded(r#"{"source":{"store":"memory"},"timeout":"10s"}"#)?)?;
    let id = worker.send(decoded(r#"{"payload":{}}"#)?).await?;
    assert_matches!(time::timeout(Duration::ZERO, worker.poll(true)).await, Err(_), "setup: a poll dropped once it was asked");
    time::sleep(Duration::from_secs(5)).await;
    assert_eq!(read(&worker, true, start).await??, (Seen::Work { id: id.clone(), attempt: 1 }, Duration::from_secs(5)), "the next poll, 5 s on");
    assert_eq!(read(&worker, false, start).await??, (Seen::Cancel { id, reason: Reason::Timeout }, Duration::from_secs(15)), "10 s after the poll that took it");
    Ok(())
}

#[test]
fn worker_opened_outside_every_runtime_runs_on_the_cores_own() -> Result<(), Box<dyn Error>> {
    let (worker, message) = (Worker::open(decoded(BARE)?)?, decoded(r#"{"payload":{}}"#)?);
    // Another runtime awaits the worker's calls, as PyO3's loop does, and makes none of the worker's I/O
    let awaiting = tokio::runtime::Builder::new_current_thread().build()?;
    let (id, got) = awaiting.block_on(async { Ok::<_, WorkerError>((worker.send(message).await?, worker.poll(true).await?)) })?;
    assert_eq!(seen(&got), Seen::Work { id, attempt: 1 }, "a send and a poll of a worker opened with no runtime current");
    Ok(())
}

/// A worker on the PostgreSQL store opens with no session made, its pool connecting at its first use, and refuses a send, which its
/// database's `Sender` makes for every process.
#[cfg(feature = "postgres")]
#[tokio::test(start_paused = true)]
async fn worker_on_the_postgresql_store_refuses_a_send_by_name() -> Result<(), Box<dyn Error>> {
    let worker = Worker::open(decoded(r#"{"source":{"store":"postgres","url":"postgres://127.0.0.1:1/none","name":"uploads"}}"#)?)?;
    assert_matches!(worker.send(decoded(r#"{"payload":{}}"#)?).await, Err(WorkerError::Shared), "a send through the worker");
    Ok(())
}

#[cfg(not(feature = "postgres"))]
#[test]
fn worker_on_the_postgresql_store_is_refused_where_the_build_leaves_it_out() -> Result<(), Box<dyn Error>> {
    let opened = Worker::open(decoded(r#"{"source":{"store":"postgres","url":"postgres://127.0.0.1:1/none","name":"uploads"}}"#)?);
    assert_matches!(opened, Err(WorkerError::Unbuilt), "a build with no `postgres` feature");
    Ok(())
}
