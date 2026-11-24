//! The worker core over the memory store: a send reaches one poll as work, and a complete removes, delays, or kills that work as `next` decides.
//!
//! A lease, named by its id and attempt, holds work while its handler runs, and shutdown reaches a binding through poll.
//! Each call takes the clock as a value: `now` is the instant a test says it is, and no test reads the real clock.

use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::{Just, ProptestConfig, Strategy, TestCaseError, any, prop, prop_assert_eq, prop_oneof, proptest};
use proptest::test_runner::FileFailurePersistence;
use rstest::rstest;
use serde::Deserialize;
use serde_json::error::Category;
use serde_json::{Deserializer, Value, json};
use serde_path_to_error::Track;
use zirbana_worker::{Envelope, Memory, Message, Outcome, Poll, Reason, Retry, Timestamp};

/// 2026-11-24T03:00:00Z in seconds of the Unix epoch, the instant each test starts from.
const START: i64 = 1_795_489_200;

/// The instant `second` seconds and `nanosecond` nanoseconds after `START`.
const fn at(second: i64, nanosecond: i32) -> Timestamp { Timestamp::constant(START + second, nanosecond) }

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

/// The poll result as a binding reads it.
fn seen(poll: Option<Poll>) -> Result<Option<Seen>, serde_json::Error> {
    poll.map(|poll| match poll {
        Poll::Work(envelope) => Ok(Seen::Work { id: envelope.id, attempt: envelope.attempt.get(), payload: serde_json::to_value(&envelope.payload)? }),
        Poll::Cancel { id, reason } => Ok(Seen::Cancel { id, reason }),
        Poll::Shutdown => Ok(Seen::Shutdown),
    })
    .transpose()
}

/// Each envelope of the dead place by its id, the attempt it died on, and its payload.
fn dead(queue: &Memory) -> Result<Vec<(String, u32, Value)>, serde_json::Error> {
    queue.dead().map(|envelope| Ok((envelope.id.clone(), envelope.attempt.get(), serde_json::to_value(&envelope.payload)?))).collect()
}

/// Second attempt, the first a retry or a lapsed lease reaches.
const SECOND: NonZero<u32> = NonZero::new(2).unwrap();

// --- [MESSAGES]

/// The `traceparent` header the golden messages carry.
const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

#[rstest]
#[case::bare(include_str!("messages/send-bare.json"), None, None, &[])]
#[case::full(include_str!("messages/send-full.json"), Some("<id>"), Some(Duration::from_secs(10)), &[("traceparent", TRACEPARENT)])]
fn send_message_decodes_from_its_golden_message(#[case] message: &str, #[case] key: Option<&str>, #[case] delay: Option<Duration>, #[case] headers: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let got = decoded::<Message>(message)?;
    let want = (json!({ "id": "<id>" }), key, delay, headers.iter().map(|&(name, text)| (name.to_owned(), text.to_owned())).collect());
    assert_eq!((serde_json::to_value(&got.payload)?, got.key.as_deref(), got.delay, got.headers), want, "message: {message}");
    Ok(())
}

#[rstest]
#[case::iso_8601("PT10S", Duration::from_secs(10))]
#[case::units_together("1h 30m", Duration::from_mins(90))]
#[case::one_nanosecond("1ns", Duration::from_nanos(1))]
#[case::days_of_24_hours("2d", Duration::from_hours(48))]
fn send_delay_reads_as_jiff_reads_a_document_time(#[case] text: &str, #[case] want: Duration) -> Result<(), Box<dyn Error>> {
    assert_eq!(decoded::<Message>(&format!(r#"{{"payload":{{}},"delay":"{text}"}}"#))?.delay, Some(want), "delay: {text}");
    Ok(())
}

#[rstest]
#[case::zero("0s", "not above zero")]
#[case::a_nanosecond_below_zero("-1ns", "not above zero")]
#[case::in_the_past("10s ago", "not above zero")]
#[case::months("1mo", "no fixed length")]
fn send_delay_not_above_zero_or_of_no_fixed_length_is_refused_at_its_field_with_its_reason(#[case] text: &str, #[case] reason: &str) {
    let got = decoded::<Message>(&format!(r#"{{"payload":{{}},"delay":"{text}"}}"#));
    assert!(matches!(&got, Err(error) if error.path().to_string() == "delay" && error.inner().classify() == Category::Data && error.inner().to_string().contains(reason)), "delay: {text}: {got:?}");
}

#[rstest]
#[case::delay_with_no_unit(r#"{"payload":{},"delay":"10"}"#, "delay")]
#[case::delay_as_a_number(r#"{"payload":{},"delay":10}"#, "delay")]
#[case::key_as_a_number(r#"{"payload":{},"key":5}"#, "key")]
#[case::field_no_send_holds(r#"{"payload":{},"after":"10s"}"#, "after")]
#[case::header_as_a_number(r#"{"payload":{},"headers":{"traceparent":1}}"#, "headers.traceparent")]
#[case::header_named_twice(r#"{"payload":{},"headers":{"traceparent":"a","traceparent":"b"}}"#, "headers")]
#[case::no_payload(r#"{"key":"<id>"}"#, ".")]
fn send_message_outside_its_form_is_refused_at_its_field(#[case] message: &str, #[case] path: &str) {
    let got = decoded::<Message>(message);
    assert!(matches!(&got, Err(error) if error.path().to_string() == path && error.inner().classify() == Category::Data), "message: {message}: {got:?}");
}

#[test]
fn work_encodes_as_its_golden_message() -> Result<(), Box<dyn Error>> {
    let work = Poll::Work(Envelope {
        id: "9007199254740993".to_owned(),
        attempt: SECOND,
        enqueued: at(0, 0),
        headers: BTreeMap::from([("traceparent".to_owned(), TRACEPARENT.to_owned())]),
        payload: decoded(r#"{"id":"<id>"}"#)?,
    });
    assert_eq!(serde_json::to_value(&work)?, decoded::<Value>(include_str!("messages/work.json"))?);
    Ok(())
}

// --- [SEND_AND_POLL]

#[test]
fn queue_with_nothing_sent_hands_out_nothing() -> Result<(), Box<dyn Error>> {
    assert_eq!(seen(Memory::new(Retry::default(), None).poll(at(0, 0)))?, None);
    Ok(())
}

#[test]
fn sent_message_is_handed_out_once_on_its_first_attempt_with_its_payload() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let id = queue.send(decoded(r#"{"payload":{"id":"<id>"}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id, attempt: 1, payload: json!({ "id": "<id>" }) }));
    assert_eq!(seen(queue.poll(at(0, 0)))?, None, "work its handler holds is handed out once");
    Ok(())
}

#[test]
fn work_holds_the_id_its_send_returned_and_the_instant_it_was_sent() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let id = queue.send(decoded(r#"{"payload":{},"delay":"10s"}"#)?, at(0, 0));
    let got = queue.poll(at(10, 0));
    assert!(matches!(&got, Some(Poll::Work(envelope)) if envelope.id == id && envelope.attempt == NonZero::<u32>::MIN && envelope.enqueued == at(0, 0)), "sent at {}: {got:?}", at(0, 0));
    Ok(())
}

#[test]
fn delayed_message_is_hidden_until_its_delay_has_passed() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let id = queue.send(decoded(r#"{"payload":{"id":"<id>"},"delay":"10s"}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(9, 999_999_999)))?, None, "a nanosecond before its delay ends");
    assert_eq!(seen(queue.poll(at(10, 0)))?, Some(Seen::Work { id, attempt: 1, payload: json!({ "id": "<id>" }) }), "as its delay ends");
    Ok(())
}

/// Counts of messages from none to two dozen, past the tenth send.
fn counts() -> impl Strategy<Value = usize> { 0_usize..24 }

proptest! {
    #![proptest_config(ProptestConfig::with_failure_persistence(FileFailurePersistence::WithSource("proptest-regressions")))]

    #[test]
    fn every_unkeyed_send_is_a_message_of_its_own_handed_out_once_in_the_order_of_send(count in counts()) {
        let mut queue = Memory::new(Retry::default(), None);
        let sent = (0..count).map(|index| decoded(&json!({ "payload": index }).to_string()).map(|message| (queue.send(message, at(0, 0)), Value::from(index)))).collect::<Result<Vec<_>, _>>()?;
        let mut handed = Vec::new();
        for _ in 0..count {
            match seen(queue.poll(at(0, 0)))? {
                Some(Seen::Work { id, attempt: 1, payload }) => handed.push((id, payload)),
                other => return Err(TestCaseError::fail(format!("work on its first attempt of {count} sent, got {other:?}"))),
            }
        }
        prop_assert_eq!(handed, sent);
        prop_assert_eq!(seen(queue.poll(at(0, 0)))?, None, "a poll past every message sent");
    }
}

#[test]
fn keyed_send_returns_the_message_that_already_holds_its_key() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let first = queue.send(decoded(r#"{"payload":{"n":1},"key":"<id>"}"#)?, at(0, 0));
    let second = queue.send(decoded(r#"{"payload":{"n":2},"key":"<id>"}"#)?, at(1, 0));
    assert_eq!(second, first, "second send of one key");
    assert_eq!(seen(queue.poll(at(1, 0)))?, Some(Seen::Work { id: first, attempt: 1, payload: json!({ "n": 1 }) }), "the first send's payload stands");
    assert_eq!(seen(queue.poll(at(1, 0)))?, None, "one message for one key");
    Ok(())
}

#[test]
fn keyed_send_returns_the_message_that_waits_out_its_delay_and_leaves_its_delay_as_it_was() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let delayed = queue.send(decoded(r#"{"payload":{"n":1},"key":"<id>","delay":"10s"}"#)?, at(0, 0));
    assert_eq!(queue.send(decoded(r#"{"payload":{"n":2},"key":"<id>","delay":"2s"}"#)?, at(3, 0)), delayed);
    assert_eq!(seen(queue.poll(at(9, 999_999_999)))?, None, "a nanosecond before the first send's delay ends");
    assert_eq!(seen(queue.poll(at(10, 0)))?, Some(Seen::Work { id: delayed, attempt: 1, payload: json!({ "n": 1 }) }), "as its first delay ends");
    assert_eq!(seen(queue.poll(at(13, 0)))?, None, "once the second send's delay would end");
    Ok(())
}

#[test]
fn keyed_send_returns_the_message_its_handler_holds_and_changes_none_of_it() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let held = queue.send(decoded(r#"{"payload":{"n":1},"key":"<id>","headers":{"Tenant":"first"}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: held.clone(), attempt: 1, payload: json!({ "n": 1 }) }), "setup: the keyed message is held");
    assert_eq!(queue.send(decoded(r#"{"payload":{"n":2},"key":"<id>","headers":{"Tenant":"second"}}"#)?, at(1, 0)), held);
    assert_eq!(seen(queue.poll(at(1, 0)))?, None, "no second message for a held key");
    queue.complete(&held, NonZero::<u32>::MIN, Outcome::Retry { delay: None }, at(2, 0));
    let want = BTreeMap::from([("Tenant".to_owned(), "first".to_owned())]);
    let got = queue.poll(at(3, 0));
    assert!(
        matches!(&got, Some(Poll::Work(envelope)) if envelope.id == held && envelope.attempt == SECOND && envelope.payload.get() == r#"{"n":1}"# && envelope.headers == want),
        "the held message as its first send wrote it: {got:?}"
    );
    Ok(())
}

#[test]
fn keyed_send_returns_the_message_that_waits_for_its_retry() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let waiting = queue.send(decoded(r#"{"payload":{"n":1},"key":"<id>"}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: waiting.clone(), attempt: 1, payload: json!({ "n": 1 }) }), "setup: the keyed message is held");
    queue.complete(&waiting, NonZero::<u32>::MIN, Outcome::Retry { delay: Some(Duration::from_secs(10)) }, at(0, 0));
    assert_eq!(queue.send(decoded(r#"{"payload":{"n":2},"key":"<id>"}"#)?, at(1, 0)), waiting);
    assert_eq!(seen(queue.poll(at(10, 0)))?, Some(Seen::Work { id: waiting, attempt: 2, payload: json!({ "n": 1 }) }), "the retried message, with the payload it was sent with");
    Ok(())
}

#[rstest]
#[case::completes(Outcome::Completed)]
#[case::dies(Outcome::Failed)]
fn key_is_free_again_once_its_message_finishes_and_every_other_key_still_names_its_message(#[case] outcome: Outcome) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let finished = queue.send(decoded(r#"{"payload":{"n":1},"key":"a"}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: finished.clone(), attempt: 1, payload: json!({ "n": 1 }) }), "setup: the message of key a is held");
    let waiting = queue.send(decoded(r#"{"payload":{"n":2},"key":"b"}"#)?, at(0, 0));
    queue.complete(&finished, NonZero::<u32>::MIN, outcome, at(1, 0));
    let fresh = queue.send(decoded(r#"{"payload":{"n":3},"key":"a"}"#)?, at(2, 0));
    assert_ne!(fresh, finished, "key a once its message ended by {outcome:?}");
    assert_eq!(queue.send(decoded(r#"{"payload":{"n":4},"key":"b"}"#)?, at(2, 0)), waiting, "key b, whose message waits");
    let handed = [seen(queue.poll(at(2, 0)))?, seen(queue.poll(at(2, 0)))?];
    assert_eq!(handed, [Some(Seen::Work { id: waiting, attempt: 1, payload: json!({ "n": 2 }) }), Some(Seen::Work { id: fresh, attempt: 1, payload: json!({ "n": 3 }) })]);
    Ok(())
}

/// Sends as an optional key each, drawn from three keys so that most repeat.
fn keys() -> impl Strategy<Value = Vec<Option<char>>> { prop::collection::vec(prop::option::of(prop::sample::select(&['a', 'b', 'c'][..])), 0..10) }

proptest! {
    #![proptest_config(ProptestConfig::with_failure_persistence(FileFailurePersistence::WithSource("proptest-regressions")))]

    #[test]
    fn sends_of_one_key_share_one_message_and_every_other_send_is_its_own(keys in keys()) {
        let mut queue = Memory::new(Retry::default(), None);
        let ids = keys
            .iter()
            .enumerate()
            .map(|(index, key)| {
                let message = key.map_or_else(|| json!({ "payload": index }), |key| json!({ "payload": index, "key": key.to_string() }));
                decoded(&message.to_string()).map(|message| queue.send(message, at(0, 0)))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let sends = keys.iter().zip(&ids).collect::<Vec<_>>();
        for (index, (key, id)) in sends.iter().enumerate() {
            for (other_key, other_id) in sends.iter().skip(index + 1) {
                prop_assert_eq!(id == other_id, key.is_some() && key == other_key, "keys {:?} and {:?} as ids {} and {}", key, other_key, id, other_id);
            }
        }
        // Collected from the last send to the first, so that each id keeps the payload of its first send
        let want = ids.iter().cloned().zip((0..ids.len()).map(Value::from)).rev().collect::<BTreeMap<_, _>>();
        let mut handed = BTreeMap::new();
        for _ in 0..want.len() {
            match seen(queue.poll(at(0, 0)))? {
                Some(Seen::Work { id, attempt: 1, payload }) => handed.insert(id, payload),
                other => return Err(TestCaseError::fail(format!("work on its first attempt of keys {keys:?}, got {other:?}"))),
            };
        }
        prop_assert_eq!(handed, want, "each message holds the payload of its key's first send");
        prop_assert_eq!(seen(queue.poll(at(0, 0)))?, None, "a poll past every message of keys {:?}", keys);
    }
}

/// JSON values of every kind but a fraction, nested a few levels, with keys of any text: a float's text need not read back as the float it was.
fn payloads() -> impl Strategy<Value = Value> {
    let leaves = prop_oneof![Just(Value::Null), any::<bool>().prop_map(Value::from), any::<i64>().prop_map(Value::from), any::<u64>().prop_map(Value::from), any::<String>().prop_map(Value::from)];
    leaves.prop_recursive(4, 64, 8, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..8).prop_map(Value::from),
            prop::collection::btree_map(any::<String>(), inner, 0..8).prop_map(|members| Value::Object(members.into_iter().collect())),
        ]
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_failure_persistence(FileFailurePersistence::WithSource("proptest-regressions")))]

    #[test]
    fn every_payload_a_send_carries_reaches_its_work_unchanged(payload in payloads()) {
        let mut queue = Memory::new(Retry::default(), None);
        let id = queue.send(decoded(&json!({ "payload": &payload }).to_string())?, at(0, 0));
        prop_assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id, attempt: 1, payload }));
    }
}

#[test]
fn headers_a_send_carries_reach_its_work_and_its_dead_envelope() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let id = queue.send(decoded(&json!({ "payload": {}, "headers": { "traceparent": TRACEPARENT, "tenant": "<tenant>" } }).to_string())?, at(0, 0));
    let want = BTreeMap::from([("tenant".to_owned(), "<tenant>".to_owned()), ("traceparent".to_owned(), TRACEPARENT.to_owned())]);
    let got = queue.poll(at(0, 0));
    assert!(matches!(&got, Some(Poll::Work(envelope)) if envelope.id == id && envelope.headers == want), "work of {want:?}: {got:?}");
    queue.complete(&id, NonZero::<u32>::MIN, Outcome::Failed, at(1, 0));
    let dead = queue.dead().map(|envelope| (envelope.id.as_str(), &envelope.headers)).collect::<Vec<_>>();
    assert_eq!(dead, [(id.as_str(), &want)], "the dead envelope of a failed send");
    Ok(())
}

#[rstest]
#[case::fraction_with_an_exponent("-12.5e2")]
#[case::number_past_every_float(r#"{"n":1e400}"#)]
fn payload_reaches_its_work_as_the_text_its_send_held(#[case] payload: &str) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let id = queue.send(decoded(&format!(r#"{{"payload":{payload}}}"#))?, at(0, 0));
    let got = queue.poll(at(0, 0));
    assert!(matches!(&got, Some(Poll::Work(envelope)) if envelope.id == id && envelope.payload.get() == payload), "payload {payload}: {got:?}");
    Ok(())
}

// --- [LEASE]

#[test]
fn work_stays_held_while_a_handler_with_no_timeout_runs() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id, attempt: 1, payload: json!({}) }), "setup: the message is held");
    assert_eq!(seen(queue.poll(at(30, 0)))?, None, "one lease after it was handed out");
    assert_eq!(seen(queue.poll(at(86_400, 0)))?, None, "a day after it was handed out");
    Ok(())
}

#[test]
fn timeout_cancels_work_and_its_lease_lapses_one_lease_after_its_last_renewal() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), Some(Duration::from_mins(2)));
    let id = queue.send(decoded(r#"{"payload":{"id":"<id>"}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({ "id": "<id>" }) }), "setup: the message is held");
    assert_eq!(seen(queue.poll(at(119, 999_999_999)))?, None, "a nanosecond before its timeout");
    assert_eq!(seen(queue.poll(at(120, 0)))?, Some(Seen::Cancel { id: id.clone(), reason: Reason::Timeout }), "at its timeout");
    // Renewed at 15 s to 105 s, the last before its timeout, a lease of 30 s ends at 135 s
    assert_eq!(seen(queue.poll(at(134, 999_999_999)))?, None, "a nanosecond before its last lease ends");
    assert_eq!(seen(queue.poll(at(135, 0)))?, Some(Seen::Work { id, attempt: 2, payload: json!({ "id": "<id>" }) }), "as its last lease ends");
    Ok(())
}

#[test]
fn work_whose_timeout_comes_before_any_renewal_lapses_one_lease_after_it_was_read() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), Some(Duration::from_secs(10)));
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    assert_eq!(seen(queue.poll(at(10, 0)))?, Some(Seen::Cancel { id: id.clone(), reason: Reason::Timeout }), "at its timeout");
    assert_eq!(seen(queue.poll(at(29, 999_999_999)))?, None, "a nanosecond before its one lease ends");
    assert_eq!(seen(queue.poll(at(30, 0)))?, Some(Seen::Work { id, attempt: 2, payload: json!({}) }), "as its one lease ends");
    Ok(())
}

#[test]
fn work_due_later_holds_back_neither_due_work_nor_its_timeout() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), Some(Duration::from_secs(10)));
    let later = queue.send(decoded(r#"{"payload":{"n":1},"delay":"1m"}"#)?, at(0, 0));
    let due = queue.send(decoded(r#"{"payload":{"n":2},"delay":"4s"}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(4, 0)))?, Some(Seen::Work { id: due.clone(), attempt: 1, payload: json!({ "n": 2 }) }), "{later} waits");
    assert_eq!(seen(queue.poll(at(13, 999_999_999)))?, None, "a nanosecond before its timeout");
    assert_eq!(seen(queue.poll(at(14, 0)))?, Some(Seen::Cancel { id: due, reason: Reason::Timeout }), "at its timeout, message {later} waiting");
    Ok(())
}

#[test]
fn timeout_seen_late_ends_the_lease_one_lease_after_its_last_renewal() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), Some(Duration::from_secs(20)));
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    // Renewed at 15 s alone, the last before its timeout of 20 s, a lease of 30 s ends at 45 s
    assert_eq!(seen(queue.poll(at(44, 0)))?, Some(Seen::Cancel { id: id.clone(), reason: Reason::Timeout }), "the first poll past its timeout");
    assert_eq!(seen(queue.poll(at(45, 0)))?, Some(Seen::Work { id, attempt: 2, payload: json!({}) }), "as its last lease ends");
    Ok(())
}

#[rstest]
#[case::completed(Outcome::Completed)]
#[case::retry_after_a_delay(Outcome::Retry { delay: Some(Duration::from_secs(1)) })]
#[case::thrown(Outcome::Retry { delay: None })]
#[case::failed(Outcome::Failed)]
fn late_handler_changes_nothing_the_next_reader_holds(#[case] late: Outcome) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), Some(Duration::from_secs(10)));
    let id = queue.send(decoded(r#"{"payload":{},"key":"<id>"}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the first reader holds it");
    assert_eq!(seen(queue.poll(at(10, 0)))?, Some(Seen::Cancel { id: id.clone(), reason: Reason::Timeout }), "setup: the first reader is cancelled");
    assert_eq!(seen(queue.poll(at(30, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 2, payload: json!({}) }), "setup: the second reader holds it");
    queue.complete(&id, NonZero::<u32>::MIN, late, at(31, 0));
    assert_eq!(queue.send(decoded(r#"{"payload":{"n":2},"key":"<id>"}"#)?, at(32, 0)), id, "its key, after the first reader's {late:?}");
    assert_eq!(seen(queue.poll(at(32, 0)))?, None, "the second reader still holds it after the first reader's {late:?}");
    queue.complete(&id, SECOND, Outcome::Failed, at(33, 0));
    assert_eq!(dead(&queue)?, [(id, 2, json!({}))], "the second reader's failure decides, after the first reader's {late:?}");
    Ok(())
}

#[test]
fn complete_before_any_read_changes_nothing() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    queue.complete(&id, NonZero::<u32>::MIN, Outcome::Failed, at(0, 0));
    assert_eq!(dead(&queue)?, Vec::new(), "a failure no reader held");
    assert_eq!(seen(queue.poll(at(1, 0)))?, Some(Seen::Work { id, attempt: 1, payload: json!({}) }), "its first read");
    Ok(())
}

#[rstest]
#[case::attempt_past_its_read(None, SECOND)]
#[case::id_never_sent(Some("<unsent>"), NonZero::<u32>::MIN)]
fn complete_naming_no_read_of_a_held_message_changes_nothing(#[case] named: Option<&str>, #[case] attempt: NonZero<u32>) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    queue.complete(named.unwrap_or(&id), attempt, Outcome::Failed, at(1, 0));
    assert_eq!(dead(&queue)?, Vec::new(), "a failure of {named:?} at attempt {attempt}");
    queue.complete(&id, NonZero::<u32>::MIN, Outcome::Failed, at(2, 0));
    assert_eq!(dead(&queue)?, [(id, 1, json!({}))], "the holder's failure decides, after one of {named:?} at attempt {attempt}");
    Ok(())
}

#[test]
fn holder_whose_lease_lapsed_completes_with_no_poll_between() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), Some(Duration::from_secs(10)));
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    queue.complete(&id, NonZero::<u32>::MIN, Outcome::Failed, at(31, 0));
    assert_eq!(dead(&queue)?, [(id, 1, json!({}))]);
    assert_eq!(seen(queue.poll(at(31, 0)))?, None);
    Ok(())
}

#[test]
fn lapsed_handler_with_no_second_reader_still_completes() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), Some(Duration::from_secs(10)));
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    assert_eq!(seen(queue.poll(at(10, 0)))?, Some(Seen::Cancel { id: id.clone(), reason: Reason::Timeout }), "setup: its handler is cancelled");
    // Decision [130] of `DESIGN.md`: completing matches a message's id and read count, which no second read has raised
    queue.complete(&id, NonZero::<u32>::MIN, Outcome::Failed, at(31, 0));
    assert_eq!(dead(&queue)?, [(id, 1, json!({}))]);
    assert_eq!(seen(queue.poll(at(32, 0)))?, None);
    Ok(())
}

// --- [COMPLETE]

#[test]
fn completed_work_is_removed_and_never_cancelled_handed_out_or_dead() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), Some(Duration::from_secs(10)));
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    queue.complete(&id, NonZero::<u32>::MIN, Outcome::Completed, at(1, 0));
    assert_eq!(seen(queue.poll(at(10, 0)))?, None, "at the timeout it no longer has");
    assert_eq!(seen(queue.poll(at(30, 0)))?, None, "at the end of the lease it no longer holds");
    assert_eq!(seen(queue.poll(at(86_400, 0)))?, None, "a day after it completed");
    assert_eq!(dead(&queue)?, Vec::new(), "the dead place after message {id} completed");
    Ok(())
}

#[test]
fn work_retried_after_a_delay_returns_once_that_delay_from_its_complete_has_passed() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let id = queue.send(decoded(r#"{"payload":{"id":"<id>"}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({ "id": "<id>" }) }), "setup: the message is held");
    queue.complete(&id, NonZero::<u32>::MIN, Outcome::Retry { delay: Some(Duration::from_secs(10)) }, at(5, 0));
    assert_eq!(seen(queue.poll(at(14, 999_999_999)))?, None, "a nanosecond before its delay ends");
    assert_eq!(seen(queue.poll(at(15, 0)))?, Some(Seen::Work { id, attempt: 2, payload: json!({ "id": "<id>" }) }), "as its delay ends");
    Ok(())
}

#[test]
fn retried_work_keeps_its_id_and_the_instant_it_was_sent() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    queue.complete(&id, NonZero::<u32>::MIN, Outcome::Retry { delay: Some(Duration::from_secs(10)) }, at(2, 0));
    let got = queue.poll(at(12, 0));
    assert!(matches!(&got, Some(Poll::Work(envelope)) if envelope.id == id && envelope.attempt == SECOND && envelope.enqueued == at(0, 0)), "sent at {}: {got:?}", at(0, 0));
    Ok(())
}

#[rstest]
#[case::default_cap(Duration::from_mins(5), 3, 0)]
#[case::cap_of_a_second_and_a_quarter(Duration::from_millis(1250), 2, 250_000_000)]
fn thrown_work_waits_one_second_then_two_never_past_its_cap(#[case] cap: Duration, #[case] second: i64, #[case] nanosecond: i32) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry { cap, ..Retry::default() }, None);
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    queue.complete(&id, NonZero::<u32>::MIN, Outcome::Retry { delay: None }, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 999_999_999)))?, None, "a nanosecond before one second");
    assert_eq!(seen(queue.poll(at(1, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 2, payload: json!({}) }), "one second after its first failure");
    queue.complete(&id, SECOND, Outcome::Retry { delay: None }, at(1, 0));
    let due = at(second, nanosecond);
    assert_eq!(seen(queue.poll(due.checked_sub(Duration::from_nanos(1))?))?, None, "a nanosecond before {due} under a cap of {cap:?}");
    assert_eq!(seen(queue.poll(due))?, Some(Seen::Work { id, attempt: 3, payload: json!({}) }), "at {due} under a cap of {cap:?}");
    Ok(())
}

#[rstest]
#[case::one_attempt(Retry { attempts: NonZero::<u32>::MIN, ..Retry::default() }, &[0], 1)]
#[case::two_attempts(Retry { attempts: SECOND, ..Retry::default() }, &[0, 1], 2)]
#[case::default_attempts(Retry::default(), &[0, 1, 3, 7, 15], 5)]
fn thrown_work_is_handed_out_on_each_attempt_and_dies_on_its_last(#[case] retry: Retry, #[case] polled: &[i64], #[case] last: u32) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(retry, None);
    let id = queue.send(decoded(r#"{"payload":{"id":"<id>"}}"#)?, at(0, 0));
    for (attempt, second) in (1_u32..).zip(polled.iter().copied()) {
        assert_eq!(seen(queue.poll(at(second, 0)))?, Some(Seen::Work { id: id.clone(), attempt, payload: json!({ "id": "<id>" }) }), "attempt {attempt} at {second} s");
        queue.complete(&id, NonZero::try_from(attempt)?, Outcome::Retry { delay: None }, at(second, 0));
    }
    assert_eq!(dead(&queue)?, [(id, last, json!({ "id": "<id>" }))]);
    assert_eq!(seen(queue.poll(at(86_400, 0)))?, None, "a day after it died");
    Ok(())
}

#[test]
fn retry_asked_on_the_last_attempt_sends_work_to_the_dead_place() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry { attempts: NonZero::<u32>::MIN, ..Retry::default() }, None);
    let id = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({}) }), "setup: the message is held");
    queue.complete(&id, NonZero::<u32>::MIN, Outcome::Retry { delay: Some(Duration::from_secs(10)) }, at(0, 0));
    assert_eq!(dead(&queue)?, [(id, 1, json!({}))]);
    assert_eq!(seen(queue.poll(at(10, 0)))?, None, "as the delay it asked for ends");
    Ok(())
}

#[test]
fn failed_work_goes_to_the_dead_place_on_its_first_attempt_and_stays_readable() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let id = queue.send(decoded(r#"{"payload":{"id":"<id>"}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: id.clone(), attempt: 1, payload: json!({ "id": "<id>" }) }), "setup: the message is held");
    queue.complete(&id, NonZero::<u32>::MIN, Outcome::Failed, at(1, 0));
    assert_eq!(dead(&queue)?, [(id, 1, json!({ "id": "<id>" }))]);
    assert_eq!(seen(queue.poll(at(86_400, 0)))?, None, "a day after it failed");
    Ok(())
}

#[test]
fn dead_place_keeps_each_dead_envelope_as_it_was_sent() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let first = queue.send(decoded(r#"{"payload":{"n":1}}"#)?, at(0, 0));
    let second = queue.send(decoded(r#"{"payload":{"n":2}}"#)?, at(4, 0));
    let handed = [seen(queue.poll(at(5, 0)))?, seen(queue.poll(at(5, 0)))?];
    assert_eq!(
        handed,
        [Some(Seen::Work { id: first.clone(), attempt: 1, payload: json!({ "n": 1 }) }), Some(Seen::Work { id: second.clone(), attempt: 1, payload: json!({ "n": 2 }) })],
        "setup: both are held"
    );
    queue.complete(&second, NonZero::<u32>::MIN, Outcome::Failed, at(6, 0));
    queue.complete(&first, NonZero::<u32>::MIN, Outcome::Failed, at(7, 0));
    let got = queue.dead().map(|envelope| (envelope.id.as_str(), envelope.attempt.get(), envelope.enqueued, envelope.payload.get())).collect::<BTreeSet<_>>();
    assert_eq!(got, BTreeSet::from([(first.as_str(), 1, at(0, 0), r#"{"n":1}"#), (second.as_str(), 1, at(4, 0), r#"{"n":2}"#)]));
    Ok(())
}

// --- [SHUTDOWN]

#[test]
fn shutdown_with_nothing_running_ends_poll_at_once_and_for_good() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let waiting = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    queue.shutdown(Duration::from_secs(30), at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Shutdown), "message {waiting} waits");
    assert_eq!(seen(queue.poll(at(0, 0)))?, None, "a poll after the shutdown, message {waiting} waiting");
    assert_eq!(seen(queue.poll(at(60, 0)))?, None, "a poll past its grace, message {waiting} waiting");
    Ok(())
}

#[test]
fn timeout_cancels_running_work_inside_a_shutdown_grace() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), Some(Duration::from_secs(10)));
    let running = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: running.clone(), attempt: 1, payload: json!({}) }), "setup: one piece runs");
    queue.shutdown(Duration::from_secs(30), at(2, 0));
    assert_eq!(seen(queue.poll(at(9, 999_999_999)))?, None, "a nanosecond before its timeout");
    assert_eq!(seen(queue.poll(at(10, 0)))?, Some(Seen::Cancel { id: running, reason: Reason::Timeout }), "at its timeout, inside the grace");
    assert_eq!(seen(queue.poll(at(10, 0)))?, Some(Seen::Shutdown), "once nothing runs");
    Ok(())
}

#[test]
fn shutdown_hands_out_nothing_while_work_runs_in_its_grace_then_cancels_it_and_ends() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let running = queue.send(decoded(r#"{"payload":{"n":1}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: running.clone(), attempt: 1, payload: json!({ "n": 1 }) }), "setup: one piece runs");
    let waiting = queue.send(decoded(r#"{"payload":{"n":2}}"#)?, at(0, 0));
    queue.shutdown(Duration::from_secs(30), at(5, 0));
    assert_eq!(seen(queue.poll(at(5, 0)))?, None, "as shutdown starts, message {waiting} waiting");
    assert_eq!(seen(queue.poll(at(34, 999_999_999)))?, None, "a nanosecond before its grace ends, message {waiting} waiting");
    assert_eq!(seen(queue.poll(at(35, 0)))?, Some(Seen::Cancel { id: running, reason: Reason::Shutdown }), "as its grace ends");
    assert_eq!(seen(queue.poll(at(35, 0)))?, Some(Seen::Shutdown), "once what ran is cancelled");
    Ok(())
}

#[test]
fn work_completed_in_its_grace_ends_poll_before_the_grace_does() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let running = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: running.clone(), attempt: 1, payload: json!({}) }), "setup: one piece runs");
    queue.shutdown(Duration::from_secs(30), at(5, 0));
    queue.complete(&running, NonZero::<u32>::MIN, Outcome::Completed, at(10, 0));
    assert_eq!(seen(queue.poll(at(10, 0)))?, Some(Seen::Shutdown));
    Ok(())
}

#[test]
fn shutdown_cancels_every_running_piece_before_it_ends() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let first = queue.send(decoded(r#"{"payload":{"n":1}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: first.clone(), attempt: 1, payload: json!({ "n": 1 }) }), "setup: the first piece runs");
    let second = queue.send(decoded(r#"{"payload":{"n":2}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: second.clone(), attempt: 1, payload: json!({ "n": 2 }) }), "setup: the second piece runs");
    queue.shutdown(Duration::from_secs(30), at(0, 0));
    let cancelled = [seen(queue.poll(at(30, 0)))?, seen(queue.poll(at(30, 0)))?]
        .into_iter()
        .map(|got| match got {
            Some(Seen::Cancel { id, reason: Reason::Shutdown }) => Ok(id),
            other => Err(format!("a cancel by shutdown, got {other:?}")),
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    assert_eq!(cancelled, BTreeSet::from([first, second]));
    assert_eq!(seen(queue.poll(at(30, 0)))?, Some(Seen::Shutdown), "once both are cancelled");
    Ok(())
}

#[test]
fn shutdown_under_no_grace_cancels_running_work_at_once() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(Retry::default(), None);
    let running = queue.send(decoded(r#"{"payload":{}}"#)?, at(0, 0));
    assert_eq!(seen(queue.poll(at(0, 0)))?, Some(Seen::Work { id: running.clone(), attempt: 1, payload: json!({}) }), "setup: one piece runs");
    queue.shutdown(Duration::ZERO, at(5, 0));
    assert_eq!(seen(queue.poll(at(5, 0)))?, Some(Seen::Cancel { id: running, reason: Reason::Shutdown }));
    assert_eq!(seen(queue.poll(at(5, 0)))?, Some(Seen::Shutdown), "once what ran is cancelled");
    Ok(())
}
