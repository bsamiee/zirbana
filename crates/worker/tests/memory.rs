use core::error::Error;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::BTreeMap;

use rstest::rstest;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant};
use zirbana_worker::{Completion, Envelope, Outcome, Poll, Polling, Reason, Worker};

use crate::{Failure, LEASE, decoded, memory};

// --- [CONSTANTS] -----------------------------------------------------------------------

const OPEN: &str = r#"{"source":{"queue":{"store":"memory"}}}"#;

const TIMED: &str = r#"{"source":{"queue":{"store":"memory"}},"timeout":"10s"}"#;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Work { id: String, attempt: u32, payload: String },
    Cancel { id: String, reason: Reason },
    Shutdown,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn read(worker: &Worker, lease: bool, start: Instant) -> Result<(Seen, Duration), Failure> {
    let answer = time::timeout(Duration::from_hours(1), worker.poll(Polling { lease })).await??;
    let seen = match answer {
        Poll::Work(Envelope { id, delivery: _, attempt, enqueued: _, headers: _, payload }) => Seen::Work { id, attempt: attempt.get(), payload: payload.get().to_owned() },
        Poll::Cancel { id, reason } => Seen::Cancel { id, reason },
        Poll::Shutdown => Seen::Shutdown,
    };
    Ok((seen, start.elapsed()))
}

async fn work(worker: &Worker) -> Result<Envelope, Failure> {
    match time::timeout(Duration::from_hours(1), worker.poll(LEASE)).await?? {
        Poll::Work(envelope) => Ok(envelope),
        Poll::Cancel { id: _, reason: _ } | Poll::Shutdown => Err(Failure::Unworked),
    }
}

async fn completed(worker: &Worker, envelope: &Envelope, outcome: Outcome) -> Result<(), Failure> {
    Ok(worker.complete(Completion { id: envelope.id.clone(), delivery: envelope.delivery.clone(), outcome }).await?)
}

// --- [SEND] ----------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn ready_work_goes_out_in_the_order_it_grows_visible_then_in_the_order_it_was_sent() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let (worker, queue) = memory(OPEN)?;
    let late = queue.send(decoded(r#"{"payload":{"n":0},"delay":"2s"}"#)?).await?;
    let mut sent = Vec::new();
    for count in 1..=10 {
        sent.push(queue.send(decoded(&format!(r#"{{"payload":{{"n":{count}}}}}"#))?).await?);
    }
    let mut handed = Vec::new();
    for _ in 0..=10 {
        handed.push(read(&worker, true, start).await?);
    }
    let ten = iter::zip(sent, 1..).map(|(id, count)| (Seen::Work { id, attempt: 1, payload: format!(r#"{{"n":{count}}}"#) }, Duration::ZERO));
    let want = ten.chain([(Seen::Work { id: late, attempt: 1, payload: r#"{"n":0}"#.to_owned() }, Duration::from_secs(2))]).collect::<Vec<_>>();
    assert_eq!(handed, want, "ten sends with no delay at once, then the one delayed 2 s as its delay ends");
    Ok(())
}

#[rstest]
#[case::completed(Outcome::Completed)]
#[case::failed(Outcome::Failed)]
#[tokio::test(start_paused = true)]
async fn keyed_send_joins_the_work_its_key_holds_until_that_work_ends(#[case] outcome: Outcome) -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let (worker, queue) = memory(OPEN)?;
    let first = queue.send(decoded(r#"{"payload":{"n":1},"key":"<key>"}"#)?).await?;
    let held = work(&worker).await?;
    assert_eq!(queue.send(decoded(r#"{"payload":{"n":2},"key":"<key>"}"#)?).await?, first, "a send of its key while its first send runs");
    completed(&worker, &held, outcome).await?;
    let fresh = queue.send(decoded(r#"{"payload":{"n":3},"key":"<key>"}"#)?).await?;
    assert_ne!(fresh, first, "a send of its key once its work ended by {outcome:?}");
    assert_eq!(read(&worker, true, start).await?, (Seen::Work { id: fresh, attempt: 1, payload: r#"{"n":3}"#.to_owned() }, Duration::ZERO), "after {outcome:?}");
    Ok(())
}

// --- [LEASE] ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn completion_inside_its_lease_decides_the_work() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let (worker, queue) = memory(TIMED)?;
    let id = queue.send(decoded(r#"{"payload":{}}"#)?).await?;
    let held = work(&worker).await?;
    assert_eq!(read(&worker, false, start).await?, (Seen::Cancel { id: id.clone(), reason: Reason::Timeout }, Duration::from_secs(10)), "setup: its timeout");
    time::sleep_until(start + Duration::from_secs(29)).await;
    completed(&worker, &held, Outcome::Failed).await?;
    let dead = queue.dead().await?.into_iter().map(|envelope| envelope.id).collect::<Vec<_>>();
    assert_eq!(dead, [id], "dead after a failure at 29 s");
    assert_matches!(time::timeout(Duration::from_mins(1), worker.poll(LEASE)).await, Err(Elapsed { .. }), "no read after the failure that decided it");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn completion_as_its_lease_lapses_leaves_the_work_waiting() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let (worker, queue) = memory(TIMED)?;
    let id = queue.send(decoded(r#"{"payload":{}}"#)?).await?;
    let held = work(&worker).await?;
    assert_eq!(read(&worker, false, start).await?, (Seen::Cancel { id, reason: Reason::Timeout }, Duration::from_secs(10)), "setup: its timeout");
    time::sleep_until(start + Duration::from_secs(30)).await;
    completed(&worker, &held, Outcome::Failed).await?;
    assert_eq!(queue.dead().await?.len(), 0, "dead after a failure at 30 s");
    assert_eq!(work(&worker).await?.attempt.get(), 2, "the read after a failure at 30 s");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn completion_of_a_lease_another_reader_replaced_changes_nothing() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let (worker, queue) = memory(TIMED)?;
    let id = queue.send(decoded(r#"{"payload":{},"key":"<key>"}"#)?).await?;
    let first = work(&worker).await?;
    assert_eq!(read(&worker, false, start).await?, (Seen::Cancel { id: id.clone(), reason: Reason::Timeout }, Duration::from_secs(10)), "setup: the first reader's timeout");
    let second = work(&worker).await?;
    assert_eq!(start.elapsed(), Duration::from_secs(30), "setup: the second read as the first lease lapses");
    completed(&worker, &first, Outcome::Failed).await?;
    assert_eq!(queue.send(decoded(r#"{"payload":{"n":2},"key":"<key>"}"#)?).await?, id, "its key after the first reader's failure");
    assert_matches!(time::timeout(Duration::from_secs(5), worker.poll(LEASE)).await, Err(Elapsed { .. }), "the second reader still holds it");
    completed(&worker, &second, Outcome::Failed).await?;
    let dead = queue.dead().await?.into_iter().map(|envelope| (envelope.id, envelope.attempt.get())).collect::<Vec<_>>();
    assert_eq!(dead, [(id, 2)], "the second reader's failure decides");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn read_past_its_attempts_hands_the_work_to_no_handler_kills_it_and_hands_out_the_next_due() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let (worker, queue) = memory(r#"{"source":{"queue":{"store":"memory"}},"timeout":"10s","retry":{"attempts":2}}"#)?;
    let spent = queue.send(decoded(r#"{"payload":{"n":1},"key":"<key>"}"#)?).await?;
    let behind = queue.send(decoded(r#"{"payload":{"n":2},"delay":"1m"}"#)?).await?;
    for (attempt, at) in [(1, 0), (2, 30)] {
        let seen = Seen::Work { id: spent.clone(), attempt, payload: r#"{"n":1}"#.to_owned() };
        assert_eq!(read(&worker, true, start).await?, (seen, Duration::from_secs(at)), "setup: read {attempt}");
        assert_eq!(read(&worker, false, start).await?, (Seen::Cancel { id: spent.clone(), reason: Reason::Timeout }, Duration::from_secs(at + 10)), "setup: read {attempt} times out");
    }
    let next = Seen::Work { id: behind, attempt: 1, payload: r#"{"n":2}"#.to_owned() };
    assert_eq!(read(&worker, true, start).await?, (next, Duration::from_mins(1)), "the poll after both reads of the first lapsed");
    let dead = queue.dead().await?.into_iter().map(|envelope| (envelope.id, envelope.attempt.get(), envelope.headers.get("dead").cloned())).collect::<Vec<_>>();
    assert_eq!(dead, [(spent.clone(), 3, Some("attempts".to_owned()))], "dead at the read that passed its attempts");
    assert_ne!(queue.send(decoded(r#"{"payload":{"n":3},"key":"<key>"}"#)?).await?, spent, "its key once it is dead");
    Ok(())
}

// --- [DEAD] ----------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn dead_work_holds_its_cause_beside_the_headers_of_its_send_for_seven_days() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let (worker, queue) = memory(OPEN)?;
    let id = queue.send(decoded(r#"{"payload":{"n":1},"headers":{"tenant":"<tenant>","dead":"<dead>"}}"#)?).await?;
    let held = work(&worker).await?;
    time::sleep(Duration::from_secs(1)).await;
    completed(&worker, &held, Outcome::Failed).await?;
    let headers = BTreeMap::from([("dead".to_owned(), "failed".to_owned()), ("tenant".to_owned(), "<tenant>".to_owned())]);
    time::sleep_until(start + Duration::from_millis(604_800_999)).await;
    let kept = queue.dead().await?.into_iter().map(|envelope| (envelope.id, envelope.headers, envelope.payload.get().to_owned())).collect::<Vec<_>>();
    assert_eq!(kept, [(id, headers, r#"{"n":1}"#.to_owned())], "a millisecond, the timer's tick, before seven days pass from its failure at 1 s");
    time::sleep(Duration::from_millis(1)).await;
    assert_eq!(queue.dead().await?.len(), 0, "as seven days pass from its failure at 1 s");
    Ok(())
}

// --- [SHUTDOWN] ------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn shutdown_hands_out_nothing_while_work_runs_in_its_grace_then_cancels_it_and_ends() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let (worker, queue) = memory(OPEN)?;
    let running = queue.send(decoded(r#"{"payload":{"n":1}}"#)?).await?;
    work(&worker).await?;
    let waiting = queue.send(decoded(r#"{"payload":{"n":2}}"#)?).await?;
    time::sleep(Duration::from_secs(5)).await;
    worker.shutdown(decoded(r#"{"grace":"30s"}"#)?);
    assert_eq!(read(&worker, true, start).await?, (Seen::Cancel { id: running, reason: Reason::Shutdown }, Duration::from_secs(35)), "as its grace ends, {waiting} waiting");
    assert_eq!(read(&worker, true, start).await?, (Seen::Shutdown, Duration::from_secs(35)), "once what ran is cancelled");
    Ok(())
}
