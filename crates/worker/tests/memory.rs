//! The worker core over the memory store: a send reaches one poll as work, and a complete removes, delays, or kills that work as `next` decides.
//!
//! A lease, named by its id and attempt, holds work while its handler runs, and shutdown reaches a binding through poll.
//! Each call takes the clock as a value: `now` is the instant a test says it is, and no test reads the real clock.

use core::error::Error;
use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::{prop, prop_assert, prop_assert_eq, proptest};
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Deserializer, Value, json};
use serde_path_to_error::Track;
use zirbana_worker::{Memory, Outcome, Poll, Reason, Timestamp};

/// The instant `second` seconds and `nanosecond` nanoseconds after 2026-11-24T03:00:00Z, the instant each test starts from.
const fn at(second: i64, nanosecond: i32) -> Timestamp { Timestamp::constant(1_795_489_200 + second, nanosecond) }

/// `message` decoded as `T`, a refusal naming the path of the field it refuses, or the root for input after the message.
fn decoded<'message, T>(message: &'message str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'message> {
    let (mut json, mut track) = (Deserializer::from_str(message), Track::new());
    T::deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track)).and_then(|value| json.end().map(|()| value)).map_err(|source| serde_path_to_error::Error::new(track.path(), source))
}

/// What a binding reads of one poll result: work by its id, attempt, and payload, a cancel by its id and reason, or the shutdown, with `None` while nothing is due.
#[derive(Debug, PartialEq)]
enum Seen {
    Work { id: String, attempt: u32, payload: Value },
    Cancel { id: String, reason: Reason },
    Shutdown,
}

/// The poll result as a binding reads it, and the delivery token its completion names, empty where it hands out no work.
fn read(poll: Option<Poll>) -> Result<(Option<Seen>, String), serde_json::Error> {
    let delivery = match &poll {
        Some(Poll::Work(envelope)) => envelope.delivery.clone(),
        Some(Poll::Cancel { id: _, reason: _ } | Poll::Shutdown) | None => String::new(),
    };
    Ok((seen(poll)?, delivery))
}

/// The poll result as a binding reads it.
fn seen(poll: Option<Poll>) -> Result<Option<Seen>, serde_json::Error> {
    poll.map(|poll| match poll {
        Poll::Work(envelope) => Ok(Seen::Work { id: envelope.id, attempt: envelope.attempt.get(), payload: serde_json::to_value(&envelope.payload)? }),
        Poll::Cancel { id, reason } => Ok(Seen::Cancel { id, reason }),
        Poll::Shutdown => Ok(Seen::Shutdown),
    })
    .transpose()
}

/// Each envelope of the dead place by its id, the attempt it died on, the cause its header `dead` names, and its payload as its send held it.
fn dead(queue: &Memory) -> Vec<(&str, u32, Option<&str>, &str)> {
    queue.dead().iter().map(|envelope| (envelope.id.as_str(), envelope.attempt.get(), envelope.headers.get("dead").map(String::as_str), envelope.payload.get())).collect()
}

/// The opening message of a worker on the memory store that states no `timeout` and no `retry`.
const BARE: &str = r#"{"source":{"store":"memory"}}"#;

/// Second attempt, the first a retry or a lapsed lease reaches.
const SECOND: NonZero<u32> = NonZero::new(2).unwrap();

/// What a timed handler's opening states: a `timeout` of 10 seconds, whose lease lapses 30 seconds after its read, before any renewal.
const TIMED: &str = r#"{"source":{"store":"memory"},"timeout":"10s"}"#;

// --- [SEND_AND_POLL]

#[test]
fn work_holds_the_id_its_send_returned_and_the_instant_it_was_sent() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let id = queue.send(decoded(r#"{"payload":{},"delay":"10s"}"#)?, at(0, 0));
    let got = queue.poll(at(10, 0), true);
    assert!(matches!(&got, Some(Poll::Work(envelope)) if envelope.id == id && envelope.attempt == NonZero::<u32>::MIN && envelope.enqueued == at(0, 0)), "sent at {}: {got:?}", at(0, 0));
    Ok(())
}

#[test]
fn delayed_message_is_hidden_until_its_delay_has_passed() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let id = queue.send(decoded(r#"{"payload":{"id":"<id>"},"delay":"10s"}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(9, 999_999_999), true))?, None, "a nanosecond before its delay ends");
    assert_eq!(seen(queue.poll(at(10, 0), true))?, Some(Seen::Work { id, attempt: 1, payload: json!({ "id": "<id>" }) }), "as its delay ends");
    Ok(())
}

#[test]
fn keyed_send_returns_the_message_that_waits_out_its_delay_and_leaves_its_delay_as_it_was() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let delayed = queue.send(decoded(r#"{"payload":{"n":1},"key":"<id>","delay":"10s"}"#)?, at(0, 0));
    assert_eq!(queue.send(decoded(r#"{"payload":{"n":2},"key":"<id>","delay":"2s"}"#)?, at(3, 0)), delayed);
    assert_eq!(seen(queue.poll(at(9, 999_999_999), true))?, None, "a nanosecond before the first send's delay ends");
    assert_eq!(seen(queue.poll(at(10, 0), true))?, Some(Seen::Work { id: delayed, attempt: 1, payload: json!({ "n": 1 }) }), "as its first delay ends");
    assert_eq!(seen(queue.poll(at(13, 0), true))?, None, "once the second send's delay would end");
    Ok(())
}

#[test]
fn keyed_send_returns_the_message_its_handler_holds_and_changes_none_of_it() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let held = queue.send(decoded(r#"{"payload":{"n":1},"key":"<id>","headers":{"Tenant":"first"}}"#)?, at(0, 0));
    let (first, held_1) = read(queue.poll(at(0, 0), true))?;
    assert_eq!(first, Some(Seen::Work { id: held.clone(), attempt: 1, payload: json!({ "n": 1 }) }), "setup: the keyed message is held");
    assert_eq!(queue.send(decoded(r#"{"payload":{"n":2},"key":"<id>","headers":{"Tenant":"second"}}"#)?, at(1, 0)), held);
    assert_eq!(seen(queue.poll(at(1, 0), true))?, None, "no second message for a held key");
    queue.complete(&held, &held_1, Outcome::Retry { delay: None }, at(2, 0));
    let want = BTreeMap::from([("Tenant".to_owned(), "first".to_owned())]);
    let got = queue.poll(at(3, 0), true);
    assert!(
        matches!(&got, Some(Poll::Work(envelope)) if envelope.id == held && envelope.attempt == SECOND && envelope.payload.get() == r#"{"n":1}"# && envelope.headers == want),
        "the held message as its first send wrote it: {got:?}"
    );
    Ok(())
}

#[test]
fn keyed_send_returns_the_message_that_waits_for_its_retry() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let waiting = queue.send(decoded(r#"{"payload":{"n":1},"key":"<id>"}"#)?, at(0, 0));
    let (got, waiting_1) = read(queue.poll(at(0, 0), true))?;
    assert_eq!(got, Some(Seen::Work { id: waiting.clone(), attempt: 1, payload: json!({ "n": 1 }) }), "setup: the keyed message is held");
    queue.complete(&waiting, &waiting_1, Outcome::Retry { delay: Some(Duration::from_secs(10)) }, at(0, 0));
    assert_eq!(queue.send(decoded(r#"{"payload":{"n":2},"key":"<id>"}"#)?, at(1, 0)), waiting);
    assert_eq!(seen(queue.poll(at(10, 0), true))?, Some(Seen::Work { id: waiting, attempt: 2, payload: json!({ "n": 1 }) }), "the retried message, with the payload it was sent with");
    Ok(())
}

#[rstest]
#[case::completes(Outcome::Completed)]
#[case::dies(Outcome::Failed)]
fn key_is_free_again_once_its_message_finishes_and_every_other_key_still_names_its_message(#[case] outcome: Outcome) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let finished = queue.send(decoded(r#"{"payload":{"n":1},"key":"a"}"#)?, at(0, 0));
    let (got, finished_1) = read(queue.poll(at(0, 0), true))?;
    assert_eq!(got, Some(Seen::Work { id: finished.clone(), attempt: 1, payload: json!({ "n": 1 }) }), "setup: the message of key a is held");
    let waiting = queue.send(decoded(r#"{"payload":{"n":2},"key":"b"}"#)?, at(0, 0));
    queue.complete(&finished, &finished_1, outcome, at(1, 0));
    let fresh = queue.send(decoded(r#"{"payload":{"n":3},"key":"a"}"#)?, at(2, 0));
    assert_ne!(fresh, finished, "key a once its message ended by {outcome:?}");
    assert_eq!(queue.send(decoded(r#"{"payload":{"n":4},"key":"b"}"#)?, at(2, 0)), waiting, "key b, whose message waits");
    let handed = [seen(queue.poll(at(2, 0), true))?, seen(queue.poll(at(2, 0), true))?];
    let want = [Some(Seen::Work { id: waiting, attempt: 1, payload: json!({ "n": 2 }) }), Some(Seen::Work { id: fresh, attempt: 1, payload: json!({ "n": 3 }) })];
    assert!(want.iter().all(|work| handed.contains(work)), "the message of key b and the fresh one of key a, in either order: {handed:?}");
    Ok(())
}

proptest! {
    /// Up to two dozen sends, past the tenth id, each with an optional key drawn from three, the empty key among them, so that most repeat.
    #[test]
    fn sends_of_one_key_share_one_message_and_every_other_send_is_its_own(keys in prop::collection::vec(prop::option::of(prop::sample::select(&["", "a", "b"][..])), 0..24)) {
        let mut queue = Memory::new(&decoded(BARE)?);
        let ids = keys
            .iter()
            .enumerate()
            .map(|(index, key)| {
                let message = key.map_or_else(|| json!({ "payload": index }), |key| json!({ "payload": index, "key": key }));
                decoded(&message.to_string()).map(|message| queue.send(message, at(0, 0)))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let sends = iter::zip(&keys, &ids).collect::<Vec<_>>();
        for (index, (key, id)) in sends.iter().enumerate() {
            for (other_key, other_id) in sends.iter().skip(index + 1) {
                prop_assert_eq!(id == other_id, key.is_some() && key == other_key, "keys {:?} and {:?} as ids {} and {}", key, other_key, id, other_id);
            }
        }
        // Each id once, with the payload of its first send, in any order
        let mut first = BTreeSet::new();
        let firsts = iter::zip(&ids, 0_usize..).filter(|&(id, _)| first.insert(id));
        let want = firsts.map(|(id, index)| Some(Seen::Work { id: id.clone(), attempt: 1, payload: Value::from(index) })).collect::<Vec<_>>();
        let handed = iter::repeat_with(|| seen(queue.poll(at(0, 0), true))).take(want.len()).collect::<Result<Vec<_>, _>>()?;
        prop_assert!(want.iter().all(|work| handed.contains(work)), "each message once with the payload of its key's first send: {:?} for {:?}", handed, keys);
        prop_assert_eq!(seen(queue.poll(at(0, 0), true))?, None, "a poll past every message of keys {:?}", keys);
    }
}

#[test]
fn headers_a_send_carries_reach_its_work_and_its_dead_envelope() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let id = queue.send(decoded(r#"{"payload":{},"headers":{"traceparent":"<traceparent>","tenant":"<tenant>","dead":"<dead>"}}"#)?, at(0, 0));
    let header = |name: &str, text: &str| (name.to_owned(), text.to_owned());
    let want = BTreeMap::from([header("dead", "<dead>"), header("tenant", "<tenant>"), header("traceparent", "<traceparent>")]);
    let got = queue.poll(at(0, 0), true);
    let Some(Poll::Work(work)) = &got else { return Err(format!("no work: {got:?}").into()) };
    assert_eq!((&work.id, &work.headers), (&id, &want), "work of {want:?}");
    queue.complete(&id, &work.delivery, Outcome::Failed, at(1, 0));
    let dead = queue.dead().iter().map(|envelope| (envelope.id.as_str(), &envelope.headers)).collect::<Vec<_>>();
    // Decisions 303 and 390: the dead place writes header `dead` naming the cause, over one its send carried, beside the others it carried
    let killed = BTreeMap::from([header("dead", "failed"), header("tenant", "<tenant>"), header("traceparent", "<traceparent>")]);
    assert_eq!(dead, [(id.as_str(), &killed)], "the dead envelope of a failed send");
    Ok(())
}

#[rstest]
#[case::fraction_with_an_exponent("-12.5e2")]
#[case::number_past_every_float(r#"{"n":1e400}"#)]
#[case::members_out_of_order_with_spaces(r#"{ "b" : 1 , "a" : [ 2 ] }"#)]
#[case::text_with_escapes(r#""a b\n""#)]
fn payload_reaches_its_work_its_retry_and_its_dead_envelope_as_the_text_its_send_held(#[case] payload: &str) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let id = queue.send(decoded(&format!(r#"{{"payload":{payload}}}"#))?, at(0, 0));
    for (second, outcome) in [(0, Outcome::Retry { delay: Some(Duration::from_secs(1)) }), (1, Outcome::Failed)] {
        let got = queue.poll(at(second, 0), true);
        let Some(Poll::Work(work)) = &got else { return Err(format!("no work at {second} s: {got:?}").into()) };
        assert_eq!((work.id.as_str(), work.payload.get()), (id.as_str(), payload), "the read at {second} s");
        queue.complete(&id, &work.delivery, outcome, at(second, 0));
    }
    assert_eq!(queue.dead().iter().map(|envelope| envelope.payload.get()).collect::<Vec<_>>(), [payload], "dead envelope of payload {payload}");
    Ok(())
}

/// A keyed send merging into a waiting message changes none of its headers, and a read after a timeout keeps the headers and the instant
/// of the first send (decisions 115 and 301).
#[test]
fn work_keeps_the_headers_and_instant_of_its_first_send_through_a_merge_and_a_timeout() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(TIMED)?);
    let id = queue.send(decoded(r#"{"payload":{},"key":"a","delay":"10s","headers":{"tenant":"first"}}"#)?, at(0, 0));
    assert_eq!(queue.send(decoded(r#"{"payload":{},"key":"a","headers":{"tenant":"second"}}"#)?, at(1, 0)), id, "setup: the second send merges");
    let first = BTreeMap::from([("tenant".to_owned(), "first".to_owned())]);
    for (second, attempt, why) in [(10, 1, "the first read"), (40, 2, "the read after its timeout at 20 s and its lapse at 40 s")] {
        if attempt == 2 {
            assert_eq!(seen(queue.poll(at(20, 0), true))?, Some(Seen::Cancel { id: id.clone(), reason: Reason::Timeout }), "setup: its timeout");
        }
        let got = queue.poll(at(second, 0), true);
        let Some(Poll::Work(work)) = &got else { return Err(format!("no work at {second} s: {got:?}").into()) };
        assert_eq!((&work.id, work.attempt.get(), &work.headers, work.enqueued), (&id, attempt, &first, at(0, 0)), "{why}");
    }
    Ok(())
}

#[test]
fn delay_past_the_last_instant_keeps_its_message_hidden_at_every_instant() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let now = Timestamp::MAX.checked_sub(Duration::from_secs(1))?;
    let id = queue.send(decoded(r#"{"payload":{},"delay":"2s"}"#)?, now);
    assert_eq!((seen(queue.poll(now, true))?, seen(queue.poll(Timestamp::MAX, true))?), (None, None), "message {id} sent a second before the last instant, delayed 2 s");
    Ok(())
}

// --- [LEASE]

/// A poll that may not lease, as a binding whose handlers are all busy sends, hands out no work and still hears a timeout's cancel, and the
/// next poll that may lease takes the work it left (decision 305).
#[test]
fn poll_that_may_not_lease_hands_out_no_work_and_still_cancels() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(TIMED)?);
    let running = queue.send(decoded(r#"{"payload":{"n":1}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0), true))?, Some(Seen::Work { id: running.clone(), attempt: 1, payload: json!({ "n": 1 }) }), "setup: one piece runs");
    let waiting = queue.send(decoded(r#"{"payload":{"n":2}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(5, 0), false))?, None, "a poll that may not lease while message {waiting} waits");
    assert_eq!(seen(queue.poll(at(10, 0), false))?, Some(Seen::Cancel { id: running, reason: Reason::Timeout }), "at the timeout of what runs");
    assert_eq!(seen(queue.poll(at(10, 0), true))?, Some(Seen::Work { id: waiting, attempt: 1, payload: json!({ "n": 2 }) }), "a poll that may lease");
    Ok(())
}

#[test]
fn work_stays_held_while_a_handler_with_no_timeout_runs() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0), true))?, Some(Seen::Work { id, attempt: 1, payload: json!({}) }), "setup: the message is held");
    assert_eq!(seen(queue.poll(at(30, 0), true))?, None, "one lease after it was handed out");
    // Decision 309: renewals never stop, so no instant a timestamp holds lapses the lease
    assert_eq!(seen(queue.poll(Timestamp::MAX, true))?, None, "at the last instant a timestamp holds");
    Ok(())
}

#[rstest]
#[case::before_any_renewal(10, 30)]
// Renewed at 15 s to 105 s, the last before its timeout, a lease of 30 s ends at 135 s
#[case::of_two_minutes(120, 135)]
// Renewed last at 249 999 999 990 s, the greatest multiple of 15 s below its timeout
#[case::of_millennia(250_000_000_000, 250_000_000_020)]
fn timeout_cancels_work_and_its_lease_lapses_one_lease_after_its_last_renewal(#[case] timeout: i64, #[case] lapse: i64) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(&format!(r#"{{"source":{{"store":"memory"}},"timeout":"{timeout}s"}}"#))?);
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0), true))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    assert_eq!(seen(queue.poll(at(timeout - 1, 999_999_999), true))?, None, "a nanosecond before its timeout of {timeout} s");
    assert_eq!(seen(queue.poll(at(timeout, 0), true))?, Some(Seen::Cancel { id: id.clone(), reason: Reason::Timeout }), "at its timeout of {timeout} s");
    assert_eq!(seen(queue.poll(at(lapse - 1, 999_999_999), true))?, None, "a nanosecond before its last lease ends at {lapse} s");
    assert_eq!(seen(queue.poll(at(lapse, 0), true))?, Some(Seen::Work { id, attempt: 2, payload: json!({}) }), "as its last lease ends at {lapse} s");
    Ok(())
}

#[test]
fn work_due_later_holds_back_neither_due_work_nor_its_timeout() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(r#"{"source":{"store":"memory"},"timeout":"10s"}"#)?);
    let later = queue.send(decoded(r#"{"payload":{"n":1},"delay":"1m"}"#)?, at(0, 0));
    let due = queue.send(decoded(r#"{"payload":{"n":2},"delay":"4s"}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(4, 0), true))?, Some(Seen::Work { id: due.clone(), attempt: 1, payload: json!({ "n": 2 }) }), "{later} waits");
    assert_eq!(seen(queue.poll(at(13, 999_999_999), true))?, None, "a nanosecond before its timeout");
    assert_eq!(seen(queue.poll(at(14, 0), true))?, Some(Seen::Cancel { id: due, reason: Reason::Timeout }), "at its timeout, message {later} waiting");
    Ok(())
}

#[test]
fn timeout_seen_late_ends_the_lease_one_lease_after_its_last_renewal() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(r#"{"source":{"store":"memory"},"timeout":"20s"}"#)?);
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0), true))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    // Renewed at 15 s alone, the last before its timeout of 20 s, a lease of 30 s ends at 45 s
    assert_eq!(seen(queue.poll(at(44, 0), true))?, Some(Seen::Cancel { id: id.clone(), reason: Reason::Timeout }), "the first poll past its timeout");
    assert_eq!(seen(queue.poll(at(45, 0), true))?, Some(Seen::Work { id, attempt: 2, payload: json!({}) }), "as its last lease ends");
    Ok(())
}

#[rstest]
#[case::completed(Outcome::Completed)]
#[case::retry_after_a_delay(Outcome::Retry { delay: Some(Duration::from_secs(1)) })]
#[case::thrown(Outcome::Retry { delay: None })]
#[case::failed(Outcome::Failed)]
fn late_handler_changes_nothing_the_next_reader_holds(#[case] late: Outcome) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(r#"{"source":{"store":"memory"},"timeout":"10s"}"#)?);
    let id = queue.send(decoded(r#"{"payload":{},"key":"<id>"}"#)?, at(0, 0));
    let (first, delivery_1) = read(queue.poll(at(0, 0), true))?;
    assert_eq!(first, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the first reader holds it");
    assert_eq!(seen(queue.poll(at(10, 0), true))?, Some(Seen::Cancel { id: id.clone(), reason: Reason::Timeout }), "setup: the first reader is cancelled");
    let (got, delivery_2) = read(queue.poll(at(30, 0), true))?;
    assert_eq!(got, Some(Seen::Work { id: id.clone(), attempt: 2, payload: json!({}) }), "setup: the second reader holds it");
    queue.complete(&id, &delivery_1, late, at(31, 0));
    assert_eq!(queue.send(decoded(r#"{"payload":{"n":2},"key":"<id>"}"#)?, at(32, 0)), id, "its key, after the first reader's {late:?}");
    assert_eq!(seen(queue.poll(at(32, 0), true))?, None, "the second reader still holds it after the first reader's {late:?}");
    queue.complete(&id, &delivery_2, Outcome::Failed, at(33, 0));
    assert_eq!(dead(&queue), [(id.as_str(), 2, Some("failed"), "{}")], "the second reader's failure decides, after the first reader's {late:?}");
    Ok(())
}

#[test]
fn complete_before_any_read_changes_nothing() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    queue.complete(&id, &id, Outcome::Failed, at(0, 0));
    assert_eq!(dead(&queue), Vec::new(), "a failure no reader held");
    assert_eq!(seen(queue.poll(at(1, 0), true))?, Some(Seen::Work { id, attempt: 1, payload: json!({}) }), "its first read");
    Ok(())
}

/// An id is the text the store issued, so another spelling of a later one names no message, and a delivery is the token of the lease that
/// holds it, so the id or the token of another read names no lease (decisions 115 and 563).
#[rstest]
#[case::id_with_a_leading_zero(|id: &str, _: &str| format!("0{id}"), |_: &str, delivery: &str| delivery.to_owned())]
#[case::id_with_a_sign(|id: &str, _: &str| format!("+{id}"), |_: &str, delivery: &str| delivery.to_owned())]
#[case::id_in_place_of_the_token(|id: &str, _: &str| id.to_owned(), |id: &str, _: &str| id.to_owned())]
#[case::token_of_another_read(|id: &str, _: &str| id.to_owned(), |_: &str, delivery: &str| format!("{delivery}0"))]
fn complete_naming_no_lease_of_a_held_message_changes_nothing(#[case] named: fn(&str, &str) -> String, #[case] token: fn(&str, &str) -> String) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    // Ten messages ahead, so the id held is past one digit
    for _ in 0..10 {
        queue.send(decoded(r#"{"payload":{},"delay":"1h"}"#)?, at(0, 0));
    }
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    let (got, delivery_1) = read(queue.poll(at(0, 0), true))?;
    assert_eq!(got, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    let (other, foreign) = (named(&id, &delivery_1), token(&id, &delivery_1));
    queue.complete(&other, &foreign, Outcome::Failed, at(1, 0));
    assert_eq!(dead(&queue), Vec::new(), "a failure of {other} under {foreign}, where {id} is held under {delivery_1}");
    queue.complete(&id, &delivery_1, Outcome::Failed, at(2, 0));
    assert_eq!(dead(&queue), [(id.as_str(), 1, Some("failed"), "{}")], "the holder's failure decides, after one of {other} under {foreign}");
    Ok(())
}

/// A lease of a handler with a `timeout` of 10 s lapses 30 s after its read, so its holder completes before then, cancelled or not, and
/// changes nothing from then on, its work read again (decision 563).
#[rstest]
#[case::cancelled_inside_its_lease(true, 29, Some("failed"))]
#[case::uncancelled_inside_its_lease(false, 29, Some("failed"))]
#[case::cancelled_as_its_lease_lapses(true, 30, None)]
#[case::uncancelled_past_its_lease(false, 31, None)]
fn holder_completes_until_its_lease_lapses_and_changes_nothing_after(#[case] cancelled: bool, #[case] second: i64, #[case] cause: Option<&str>) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(TIMED)?);
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    let (got, delivery_1) = read(queue.poll(at(0, 0), true))?;
    assert_eq!(got, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    if cancelled {
        assert_eq!(seen(queue.poll(at(10, 0), true))?, Some(Seen::Cancel { id: id.clone(), reason: Reason::Timeout }), "setup: its handler is cancelled");
    }
    queue.complete(&id, &delivery_1, Outcome::Failed, at(second, 0));
    let killed = cause.map(|cause| (id.as_str(), 1, Some(cause), "{}")).into_iter().collect::<Vec<_>>();
    assert_eq!(dead(&queue), killed, "a failure at {second} s, cancelled: {cancelled}");
    let again = cause.is_none().then(|| Seen::Work { id: id.clone(), attempt: 2, payload: json!({}) });
    assert_eq!(seen(queue.poll(at(31, 0), true))?, again, "a read at 31 s after a failure at {second} s, cancelled: {cancelled}");
    Ok(())
}

#[test]
fn read_past_its_attempts_hands_the_work_to_no_handler_kills_it_and_hands_out_the_next_due() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(r#"{"source":{"store":"memory"},"timeout":"10s","retry":{"attempts":2}}"#)?);
    let spent = queue.send(decoded(r#"{"payload":{"n":1},"key":"<id>"}"#)?, at(0, 0));
    let behind = queue.send(decoded(r#"{"payload":{"n":2},"delay":"1m"}"#)?, at(0, 0));
    // A timeout before any renewal ends each lease 30 s after its read: reads at 0 s and 30 s, and a third read at 60 s, as message {behind}'s delay ends
    for (attempt, read) in [(1, 0), (2, 30)] {
        assert_eq!(seen(queue.poll(at(read, 0), true))?, Some(Seen::Work { id: spent.clone(), attempt, payload: json!({ "n": 1 }) }), "setup: read {attempt} at {read} s");
        assert_eq!(seen(queue.poll(at(read + 10, 0), true))?, Some(Seen::Cancel { id: spent.clone(), reason: Reason::Timeout }), "setup: read {attempt} times out");
    }
    // Decision 390: the third read and message {behind}'s first fall at 60 s, and the third reaches no handler and kills its message in the
    // same poll, so whichever is read first, the first poll hands out message {behind} and the next finds nothing
    assert_eq!(seen(queue.poll(at(60, 0), true))?, Some(Seen::Work { id: behind, attempt: 1, payload: json!({ "n": 2 }) }), "the first poll at 60 s");
    assert_eq!(seen(queue.poll(at(60, 0), true))?, None, "the second poll at 60 s");
    assert_eq!(dead(&queue), [(spent.as_str(), 3, Some("attempts"), r#"{"n":1}"#)], "dead at the read count of the read that passed its attempts");
    assert_ne!(queue.send(decoded(r#"{"payload":{"n":3},"key":"<id>"}"#)?, at(60, 0)), spent, "its key, once it is dead");
    Ok(())
}

// --- [COMPLETE]

#[test]
fn completed_work_is_removed_and_never_cancelled_handed_out_or_dead() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(r#"{"source":{"store":"memory"},"timeout":"10s"}"#)?);
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    let (got, delivery_1) = read(queue.poll(at(0, 0), true))?;
    assert_eq!(got, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    queue.complete(&id, &delivery_1, Outcome::Completed, at(1, 0));
    assert_eq!(seen(queue.poll(at(10, 0), true))?, None, "at the timeout it no longer has");
    assert_eq!(seen(queue.poll(at(30, 0), true))?, None, "at the end of the lease it no longer holds");
    assert_eq!(seen(queue.poll(at(86_400, 0), true))?, None, "a day after it completed");
    assert_eq!(dead(&queue), Vec::new(), "the dead place after message {id} completed");
    Ok(())
}

#[test]
fn work_retried_after_a_delay_returns_once_that_delay_from_its_complete_has_passed() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let id = queue.send(decoded(r#"{"payload":{"id":"<id>"}}"#)?, at(0, 0));
    let (got, delivery_1) = read(queue.poll(at(0, 0), true))?;
    assert_eq!(got, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({ "id": "<id>" }) }), "setup: the message is held");
    queue.complete(&id, &delivery_1, Outcome::Retry { delay: Some(Duration::from_secs(10)) }, at(5, 0));
    assert_eq!(seen(queue.poll(at(14, 999_999_999), true))?, None, "a nanosecond before its delay ends");
    assert_eq!(seen(queue.poll(at(15, 0), true))?, Some(Seen::Work { id, attempt: 2, payload: json!({ "id": "<id>" }) }), "as its delay ends");
    Ok(())
}

#[test]
fn retried_work_keeps_its_id_and_the_instant_it_was_sent() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    let (first, delivery_1) = read(queue.poll(at(0, 0), true))?;
    assert_eq!(first, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    queue.complete(&id, &delivery_1, Outcome::Retry { delay: Some(Duration::from_secs(10)) }, at(2, 0));
    let got = queue.poll(at(12, 0), true);
    assert!(matches!(&got, Some(Poll::Work(envelope)) if envelope.id == id && envelope.attempt == SECOND && envelope.enqueued == at(0, 0)), "sent at {}: {got:?}", at(0, 0));
    Ok(())
}

#[rstest]
#[case::default_cap("5m", 3, 0)]
#[case::cap_of_a_second_and_a_quarter("1250ms", 2, 250_000_000)]
fn thrown_work_waits_one_second_then_two_never_past_its_cap(#[case] cap: &str, #[case] second: i64, #[case] nanosecond: i32) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(&format!(r#"{{"source":{{"store":"memory"}},"retry":{{"cap":"{cap}"}}}}"#))?);
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    let (first, delivery_1) = read(queue.poll(at(0, 0), true))?;
    assert_eq!(first, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    queue.complete(&id, &delivery_1, Outcome::Retry { delay: None }, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 999_999_999), true))?, None, "a nanosecond before one second");
    let (got, delivery_2) = read(queue.poll(at(1, 0), true))?;
    assert_eq!(got, Some(Seen::Work { id: id.clone(), attempt: 2, payload: json!({}) }), "one second after its first failure");
    queue.complete(&id, &delivery_2, Outcome::Retry { delay: None }, at(1, 0));
    let due = at(second, nanosecond);
    assert_eq!(seen(queue.poll(due.checked_sub(Duration::from_nanos(1))?, true))?, None, "a nanosecond before {due} under a cap of {cap}");
    assert_eq!(seen(queue.poll(due, true))?, Some(Seen::Work { id, attempt: 3, payload: json!({}) }), "at {due} under a cap of {cap}");
    Ok(())
}

#[rstest]
#[case::one_attempt(r#"{"source":{"store":"memory"},"retry":{"attempts":1}}"#, &[0], 1)]
#[case::two_attempts(r#"{"source":{"store":"memory"},"retry":{"attempts":2}}"#, &[0, 1], 2)]
#[case::default_attempts(BARE, &[0, 1, 3, 7, 15], 5)]
fn thrown_work_is_handed_out_on_each_attempt_and_dies_on_its_last(#[case] open: &str, #[case] polled: &[i64], #[case] last: u32) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(open)?);
    let id = queue.send(decoded(r#"{"payload":{"id":"<id>"}}"#)?, at(0, 0));
    for (attempt, second) in (1_u32..).zip(polled.iter().copied()) {
        let (got, delivery) = read(queue.poll(at(second, 0), true))?;
        assert_eq!(got, Some(Seen::Work { id: id.clone(), attempt, payload: json!({ "id": "<id>" }) }), "attempt {attempt} at {second} s");
        queue.complete(&id, &delivery, Outcome::Retry { delay: None }, at(second, 0));
    }
    assert_eq!(dead(&queue), [(id.as_str(), last, Some("attempts"), r#"{"id":"<id>"}"#)]);
    assert_eq!(seen(queue.poll(at(86_400, 0), true))?, None, "a day after it died");
    Ok(())
}

#[test]
fn failed_work_goes_to_the_dead_place_on_its_first_attempt_and_stays_readable() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let id = queue.send(decoded(r#"{"payload":{"id":"<id>"}}"#)?, at(0, 0));
    let (got, delivery_1) = read(queue.poll(at(0, 0), true))?;
    assert_eq!(got, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({ "id": "<id>" }) }), "setup: the message is held");
    queue.complete(&id, &delivery_1, Outcome::Failed, at(1, 0));
    assert_eq!(dead(&queue), [(id.as_str(), 1, Some("failed"), r#"{"id":"<id>"}"#)]);
    assert_eq!(seen(queue.poll(at(86_400, 0), true))?, None, "a day after it failed");
    Ok(())
}

#[test]
fn dead_place_keeps_each_dead_envelope_as_it_was_sent() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let first = queue.send(decoded(r#"{"payload":{"n":1}}"#)?, at(0, 0));
    let second = queue.send(decoded(r#"{"payload":{"n":2}}"#)?, at(4, 0));
    let handed = [read(queue.poll(at(5, 0), true))?, read(queue.poll(at(5, 0), true))?];
    let want = [Some(Seen::Work { id: first.clone(), attempt: 1, payload: json!({ "n": 1 }) }), Some(Seen::Work { id: second.clone(), attempt: 1, payload: json!({ "n": 2 }) })];
    assert!(want.iter().all(|work| handed.iter().any(|(got, _)| got == work)), "setup: both are held, in either order: {handed:?}");
    for (at_second, id) in [(6, &second), (7, &first)] {
        let held = handed.iter().find_map(|(got, delivery)| matches!(got, Some(Seen::Work { id: work, attempt: _, payload: _ }) if work == id).then_some(delivery));
        queue.complete(id, held.map_or("", String::as_str), Outcome::Failed, at(at_second, 0));
    }
    // Sorted, since the dead place promises no order, and kept as a list, since each death adds one envelope
    let mut got = queue.dead().iter().map(|kept| (kept.id.as_str(), kept.attempt.get(), kept.enqueued, kept.payload.get())).collect::<Vec<_>>();
    got.sort_unstable();
    assert_eq!(got, [(first.as_str(), 1, at(0, 0), r#"{"n":1}"#), (second.as_str(), 1, at(4, 0), r#"{"n":2}"#)]);
    Ok(())
}

// --- [SHUTDOWN]

#[test]
fn shutdown_with_nothing_running_ends_poll_at_once_and_for_good() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let waiting = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    queue.shutdown(decoded(r#"{"grace":"30s"}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0), true))?, Some(Seen::Shutdown), "message {waiting} waits");
    assert_eq!(seen(queue.poll(at(0, 0), true))?, None, "a poll after the shutdown, message {waiting} waiting");
    assert_eq!(seen(queue.poll(at(60, 0), true))?, None, "a poll past its grace, message {waiting} waiting");
    Ok(())
}

#[test]
fn timeout_cancels_running_work_inside_a_shutdown_grace() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(r#"{"source":{"store":"memory"},"timeout":"10s"}"#)?);
    let running = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0), true))?, Some(Seen::Work { id: running.clone(), attempt: 1, payload: json!({}) }), "setup: one piece runs");
    queue.shutdown(decoded(r#"{"grace":"30s"}"#)?, at(2, 0));
    assert_eq!(seen(queue.poll(at(9, 999_999_999), true))?, None, "a nanosecond before its timeout");
    assert_eq!(seen(queue.poll(at(10, 0), true))?, Some(Seen::Cancel { id: running, reason: Reason::Timeout }), "at its timeout, inside the grace");
    assert_eq!(seen(queue.poll(at(10, 0), true))?, Some(Seen::Shutdown), "once nothing runs");
    Ok(())
}

#[test]
fn shutdown_hands_out_nothing_while_work_runs_in_its_grace_then_cancels_it_and_ends() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let running = queue.send(decoded(r#"{"payload":{"n":1}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0), true))?, Some(Seen::Work { id: running.clone(), attempt: 1, payload: json!({ "n": 1 }) }), "setup: one piece runs");
    let waiting = queue.send(decoded(r#"{"payload":{"n":2}}"#)?, at(0, 0));
    queue.shutdown(decoded(r#"{"grace":"30s"}"#)?, at(5, 0));
    assert_eq!(seen(queue.poll(at(5, 0), true))?, None, "as shutdown starts, message {waiting} waiting");
    assert_eq!(seen(queue.poll(at(34, 999_999_999), true))?, None, "a nanosecond before its grace ends, message {waiting} waiting");
    assert_eq!(seen(queue.poll(at(35, 0), true))?, Some(Seen::Cancel { id: running, reason: Reason::Shutdown }), "as its grace ends");
    assert_eq!(seen(queue.poll(at(35, 0), true))?, Some(Seen::Shutdown), "once what ran is cancelled");
    Ok(())
}

#[test]
fn work_completed_in_its_grace_ends_poll_before_the_grace_does() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let running = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    let (got, running_1) = read(queue.poll(at(0, 0), true))?;
    assert_eq!(got, Some(Seen::Work { id: running.clone(), attempt: 1, payload: json!({}) }), "setup: one piece runs");
    queue.shutdown(decoded(r#"{"grace":"30s"}"#)?, at(5, 0));
    queue.complete(&running, &running_1, Outcome::Completed, at(10, 0));
    assert_eq!(seen(queue.poll(at(10, 0), true))?, Some(Seen::Shutdown));
    Ok(())
}

#[test]
fn shutdown_cancels_every_running_piece_before_it_ends() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let first = queue.send(decoded(r#"{"payload":{"n":1}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0), true))?, Some(Seen::Work { id: first.clone(), attempt: 1, payload: json!({ "n": 1 }) }), "setup: the first piece runs");
    let second = queue.send(decoded(r#"{"payload":{"n":2}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0), true))?, Some(Seen::Work { id: second.clone(), attempt: 1, payload: json!({ "n": 2 }) }), "setup: the second piece runs");
    queue.shutdown(decoded(r#"{"grace":"30s"}"#)?, at(0, 0));
    let cancelled = [seen(queue.poll(at(30, 0), true))?, seen(queue.poll(at(30, 0), true))?];
    let cancel = |id: &str| Some(Seen::Cancel { id: id.to_owned(), reason: Reason::Shutdown });
    assert!(cancelled == [cancel(&first), cancel(&second)] || cancelled == [cancel(&second), cancel(&first)], "either order: {cancelled:?}");
    assert_eq!(seen(queue.poll(at(30, 0), true))?, Some(Seen::Shutdown), "once both are cancelled");
    Ok(())
}

#[test]
fn shutdown_asked_again_moves_neither_its_grace_nor_its_end() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(&decoded(BARE)?);
    let running = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0), true))?, Some(Seen::Work { id: running.clone(), attempt: 1, payload: json!({}) }), "setup: one piece runs");
    queue.shutdown(decoded(r#"{"grace":"10s"}"#)?, at(5, 0));
    queue.shutdown(decoded(r#"{"grace":"1m"}"#)?, at(10, 0));
    assert_eq!(seen(queue.poll(at(14, 999_999_999), true))?, None, "a nanosecond before the first grace ends");
    assert_eq!(seen(queue.poll(at(15, 0), true))?, Some(Seen::Cancel { id: running, reason: Reason::Shutdown }), "as the first grace ends");
    assert_eq!(seen(queue.poll(at(15, 0), true))?, Some(Seen::Shutdown), "once what ran is cancelled");
    queue.shutdown(decoded(r#"{"grace":"10s"}"#)?, at(20, 0));
    assert_eq!(seen(queue.poll(at(20, 0), true))?, None, "a poll after the shutdown, asked once more");
    Ok(())
}
