use core::error::Error;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::BTreeMap;

use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_worker::{Envelope, Memory, Outcome, Poll, StoreKind, WorkerError};

use crate::decoded;

// --- [CONSTANTS] -----------------------------------------------------------------------

const OPEN: &str = r#"{"source":{"queue":{"store":"memory"}}}"#;

const TIMED: &str = r#"{"source":{"queue":{"store":"memory"}},"timeout":"10s"}"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn at(second: i64, nanosecond: i32) -> Timestamp { Timestamp::constant(1_795_489_200 + second, nanosecond) }

fn seen(poll: Option<Poll>) -> Result<Value, serde_json::Error> {
    match poll {
        Some(Poll::Work(Envelope { id, delivery: _, attempt, enqueued: _, headers: _, payload })) =>
            Ok(json!({ "work": { "id": id, "attempt": attempt, "payload": serde_json::to_value(&payload)? } })),
        Some(answer @ (Poll::Cancel { id: _, reason: _ } | Poll::Shutdown)) => serde_json::to_value(answer),
        None => Ok(Value::Null),
    }
}

fn work(poll: Option<Poll>) -> Option<Envelope> {
    match poll {
        Some(Poll::Work(envelope)) => Some(envelope),
        Some(Poll::Cancel { id: _, reason: _ } | Poll::Shutdown) | None => None,
    }
}

// --- [OPEN] ----------------------------------------------------------------------------

#[test]
fn opening_of_the_postgres_store_is_refused_naming_it() -> Result<(), Box<dyn Error>> {
    let opening = decoded(r#"{"source":{"queue":{"store":"postgres","url":"postgres://localhost:5432/app","name":"jobs"}}}"#)?;
    assert_matches!(Memory::new(&opening), Err(WorkerError::Opened { store: StoreKind::Postgres }));
    Ok(())
}

// --- [SEND] ----------------------------------------------------------------------------

#[test]
fn ready_work_goes_out_in_the_order_it_grows_visible_then_in_the_order_it_was_sent() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(OPEN)?)?;
    let late = queue.send(decoded(r#"{"payload":{"n":0},"delay":"2s"}"#)?, at(0, 0));
    let sent = (1..=10).map(|count| decoded(&format!(r#"{{"payload":{{"n":{count}}}}}"#)).map(|message| queue.send(message, at(0, 0)))).collect::<Result<Vec<_>, _>>()?;
    let handed = iter::repeat_with(|| seen(queue.poll(at(1, 999_999_999), true))).take(11).collect::<Result<Vec<_>, _>>()?;
    let want = iter::zip(&sent, 1..).map(|(id, count)| json!({ "work": { "id": id, "attempt": 1, "payload": { "n": count } } })).chain([Value::Null]).collect::<Vec<_>>();
    assert_eq!(handed, want, "ten sends with no delay, then the one delayed 2 s, a nanosecond before its delay ends");
    assert_eq!(seen(queue.poll(at(2, 0), true))?, json!({ "work": { "id": late, "attempt": 1, "payload": { "n": 0 } } }), "as its delay ends");
    Ok(())
}

#[test]
fn work_holds_the_instant_of_its_send_to_the_microsecond() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(OPEN)?)?;
    queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 123_456_789));
    let held = work(queue.poll(at(1, 0), true)).ok_or("no work at 1 s")?;
    assert_eq!(held.enqueued, at(0, 123_456_000), "sent at {}", at(0, 123_456_789));
    Ok(())
}

#[rstest]
#[case::completed(Outcome::Completed)]
#[case::failed(Outcome::Failed)]
fn keyed_send_joins_the_work_its_key_holds_until_that_work_ends(#[case] outcome: Outcome) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(OPEN)?)?;
    let first = queue.send(decoded(r#"{"payload":{"n":1},"key":"<key>"}"#)?, at(0, 0));
    let held = work(queue.poll(at(0, 0), true)).ok_or("setup: no work at 0 s")?;
    assert_eq!(queue.send(decoded(r#"{"payload":{"n":2},"key":"<key>"}"#)?, at(1, 0)), first, "a send of its key while its first send runs");
    queue.complete(&held.id, &held.delivery, outcome, at(2, 0));
    let fresh = queue.send(decoded(r#"{"payload":{"n":3},"key":"<key>"}"#)?, at(3, 0));
    assert_ne!(fresh, first, "a send of its key once its work ended by {outcome:?}");
    assert_eq!(seen(queue.poll(at(3, 0), true))?, json!({ "work": { "id": fresh, "attempt": 1, "payload": { "n": 3 } } }), "after {outcome:?}");
    Ok(())
}

// --- [LEASE] ---------------------------------------------------------------------------

#[test]
fn poll_that_may_not_lease_hands_out_no_work_and_still_cancels() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(TIMED)?)?;
    let running = queue.send(decoded(r#"{"payload":{"n":1}}"#)?, at(0, 0));
    work(queue.poll(at(0, 0), true)).ok_or("setup: no work at 0 s")?;
    let waiting = queue.send(decoded(r#"{"payload":{"n":2}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(5, 0), false))?, Value::Null, "a poll that may not lease while message {waiting} waits");
    assert_eq!(seen(queue.poll(at(10, 0), false))?, json!({ "cancel": { "id": running, "reason": "timeout" } }), "at the timeout of what runs");
    assert_eq!(seen(queue.poll(at(10, 0), true))?, json!({ "work": { "id": waiting, "attempt": 1, "payload": { "n": 2 } } }), "a poll that may lease");
    Ok(())
}

#[rstest]
#[case::inside_its_lease(29, 1, Value::Null)]
#[case::as_its_lease_lapses(30, 0, json!({ "attempt": 2 }))]
fn completion_decides_until_its_lease_lapses_and_after_leaves_the_work_waiting(#[case] second: i64, #[case] dead: usize, #[case] again: Value) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(TIMED)?)?;
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    let held = work(queue.poll(at(0, 0), true)).ok_or("setup: no work at 0 s")?;
    assert_eq!(seen(queue.poll(at(10, 0), true))?, json!({ "cancel": { "id": id, "reason": "timeout" } }), "setup: its timeout");
    queue.complete(&id, &held.delivery, Outcome::Failed, at(second, 0));
    assert_eq!(queue.dead(at(second, 0)).count(), dead, "dead after a failure at {second} s");
    let next = work(queue.poll(at(31, 0), true)).map(|envelope| json!({ "attempt": envelope.attempt }));
    assert_eq!(next.unwrap_or(Value::Null), again, "the read at 31 s after a failure at {second} s");
    Ok(())
}

#[test]
fn completion_of_a_lease_another_reader_replaced_changes_nothing() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(TIMED)?)?;
    let id = queue.send(decoded(r#"{"payload":{},"key":"<key>"}"#)?, at(0, 0));
    let first = work(queue.poll(at(0, 0), true)).ok_or("setup: no work at 0 s")?;
    assert_eq!(seen(queue.poll(at(10, 0), true))?, json!({ "cancel": { "id": id, "reason": "timeout" } }), "setup: the first reader's timeout");
    let second = work(queue.poll(at(30, 0), true)).ok_or("setup: no work once the first lease lapses at 30 s")?;
    queue.complete(&id, &first.delivery, Outcome::Failed, at(31, 0));
    assert_eq!(queue.send(decoded(r#"{"payload":{"n":2},"key":"<key>"}"#)?, at(32, 0)), id, "its key after the first reader's failure");
    assert_eq!(seen(queue.poll(at(32, 0), true))?, Value::Null, "the second reader still holds it");
    queue.complete(&id, &second.delivery, Outcome::Failed, at(33, 0));
    let dead = queue.dead(at(33, 0)).map(|envelope| (envelope.id.as_str(), envelope.attempt.get())).collect::<Vec<_>>();
    assert_eq!(dead, [(id.as_str(), 2)], "the second reader's failure decides");
    Ok(())
}

#[test]
fn read_past_its_attempts_hands_the_work_to_no_handler_kills_it_and_hands_out_the_next_due() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(r#"{"source":{"queue":{"store":"memory"}},"timeout":"10s","retry":{"attempts":2}}"#)?)?;
    let spent = queue.send(decoded(r#"{"payload":{"n":1},"key":"<key>"}"#)?, at(0, 0));
    let behind = queue.send(decoded(r#"{"payload":{"n":2},"delay":"1m"}"#)?, at(0, 0));
    for (attempt, read) in [(1, 0), (2, 30)] {
        assert_eq!(seen(queue.poll(at(read, 0), true))?, json!({ "work": { "id": spent, "attempt": attempt, "payload": { "n": 1 } } }), "setup: read {attempt}");
        assert_eq!(seen(queue.poll(at(read + 10, 0), true))?, json!({ "cancel": { "id": spent, "reason": "timeout" } }), "setup: read {attempt} times out");
    }
    assert_eq!(seen(queue.poll(at(60, 0), true))?, json!({ "work": { "id": behind, "attempt": 1, "payload": { "n": 2 } } }), "the poll at 60 s");
    let dead = queue.dead(at(60, 0)).map(|envelope| (envelope.id.as_str(), envelope.attempt.get(), envelope.headers.get("dead").map(String::as_str))).collect::<Vec<_>>();
    assert_eq!(dead, [(spent.as_str(), 3, Some("attempts"))], "dead at the read that passed its attempts");
    assert_ne!(queue.send(decoded(r#"{"payload":{"n":3},"key":"<key>"}"#)?, at(60, 0)), spent, "its key once it is dead");
    Ok(())
}

// --- [DEAD] ----------------------------------------------------------------------------

#[test]
fn dead_work_holds_its_cause_beside_the_headers_of_its_send_for_seven_days() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(OPEN)?)?;
    let id = queue.send(decoded(r#"{"payload":{"n":1},"headers":{"tenant":"<tenant>","dead":"<dead>"}}"#)?, at(0, 0));
    let held = work(queue.poll(at(0, 0), true)).ok_or("setup: no work at 0 s")?;
    queue.complete(&id, &held.delivery, Outcome::Failed, at(1, 0));
    let headers = BTreeMap::from([("dead".to_owned(), "failed".to_owned()), ("tenant".to_owned(), "<tenant>".to_owned())]);
    let last = at(604_801, 0).checked_sub(Duration::from_nanos(1))?;
    let kept = queue.dead(last).map(|envelope| (envelope.id.as_str(), &envelope.headers, envelope.payload.get())).collect::<Vec<_>>();
    assert_eq!(kept, [(id.as_str(), &headers, r#"{"n":1}"#)], "a nanosecond before seven days pass from its failure at 1 s");
    assert_eq!(queue.dead(at(604_801, 0)).count(), 0, "as seven days pass from its failure at 1 s");
    Ok(())
}

// --- [SHUTDOWN] ------------------------------------------------------------------------

#[test]
fn shutdown_hands_out_nothing_while_work_runs_in_its_grace_then_cancels_it_and_ends() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(OPEN)?)?;
    let running = queue.send(decoded(r#"{"payload":{"n":1}}"#)?, at(0, 0));
    work(queue.poll(at(0, 0), true)).ok_or("setup: no work at 0 s")?;
    let waiting = queue.send(decoded(r#"{"payload":{"n":2}}"#)?, at(0, 0));
    queue.shutdown(decoded(r#"{"grace":"30s"}"#)?, at(5, 0));
    assert_eq!(seen(queue.poll(at(34, 999_999_999), true))?, Value::Null, "a nanosecond before its grace ends, message {waiting} waiting");
    assert_eq!(seen(queue.poll(at(35, 0), true))?, json!({ "cancel": { "id": running, "reason": "shutdown" } }), "as its grace ends");
    assert_eq!(seen(queue.poll(at(35, 0), true))?, json!("shutdown"), "once what ran is cancelled");
    assert_eq!(seen(queue.poll(at(35, 0), true))?, Value::Null, "after its last answer, message {waiting} waiting");
    Ok(())
}
