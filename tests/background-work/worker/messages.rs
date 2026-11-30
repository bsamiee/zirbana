use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use insta::assert_snapshot;
use jiff::Timestamp;
use rstest::rstest;
use serde::Deserialize;
use serde_json::error::Category;
use serde_path_to_error::{Path, Segment};
use zirbana_worker::{Answer, Call, Cancel, Complete, Envelope, Lease, Open, Outcome, Poll, PositiveDuration, Queue, Reason, Reply, Retry, Send, Source, Stop, Stream, Waited};
use zirbana_worker_tests::{Failed, decoded};

// --- [CONSTANTS] -----------------------------------------------------------------------

const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn lease() -> Lease { Lease { id: "9007199254740993".to_owned(), delivery: "01a2127a-5c3e-7c01-9d6f-2f1b3c4d5e6f".to_owned(), attempt: const { NonZero::new(2).unwrap() } } }

// --- [DECODE]

#[rstest]
#[case::iso_8601(r#""PT10S""#, Duration::from_secs(10))]
#[case::units_together(r#""1h 30m""#, Duration::from_mins(90))]
#[case::one_microsecond(r#""1us""#, Duration::from_micros(1))]
#[case::days_of_24_hours(r#""2d""#, Duration::from_hours(48))]
fn time_reads_the_document_grammar_of_a_length_above_zero(#[case] text: &str, #[case] want: Duration) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    assert_eq!(decoded::<PositiveDuration>(text)?.get(), want, "time: {text}");
    Ok(())
}

#[rstest]
#[case::the_most_a_store_holds(Duration::from_micros(i64::MAX.cast_unsigned()), true)]
#[case::one_microsecond_past_it(Duration::from_micros(i64::MAX.cast_unsigned()) + Duration::from_micros(1), false)]
#[case::the_most_whole_seconds_a_duration_holds(Duration::from_secs(u64::MAX), false)]
fn time_holds_lengths_to_the_most_microseconds_a_store_counts(#[case] length: Duration, #[case] held: bool) {
    assert_eq!(PositiveDuration::new(length).is_some(), held, "a time of {length:?}, where PostgreSQL's interval and each store's deadline count signed 64-bit microseconds");
}

#[rstest]
#[case::bare(r#"{"source":{"queue":{"store":"memory"}}}"#, None, None, 5, Duration::from_mins(5))]
#[case::full(r#"{"source":{"queue":{"store":"memory"}},"timeout":"2m","retry":{"attempts":3,"cap":"90s"},"version":"build-7"}"#, None, Some(Duration::from_mins(2)), 3, Duration::from_secs(90))]
#[case::postgres(
    r#"{"source":{"queue":{"store":"postgres","url":"postgres://media@db:5432/media","name":"uploads"}}}"#,
    Some(("postgres://media@db:5432/media", "uploads")),
    None,
    5,
    Duration::from_mins(5)
)]
#[case::stream(
    r#"{"source":{"stream":{"store":"postgres","url":"postgres://db/activity","name":"activity","app":"api","worker":"feed"}}}"#,
    Some(("postgres://db/activity", "activity")),
    None,
    5,
    Duration::from_mins(5)
)]
#[case::most_attempts_with_no_cap(r#"{"source":{"queue":{"store":"memory"}},"retry":{"attempts":2147483646}}"#, None, None, 2_147_483_646, Duration::from_mins(5))]
fn worker_opens_from_its_message_with_the_defaults_of_what_it_leaves_out(
    #[case] message: &str,
    #[case] link: Option<(&str, &str)>,
    #[case] timeout: Option<Duration>,
    #[case] attempts: u32,
    #[case] cap: Duration,
) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let Open { source, timeout: stated, retry: Retry { attempts: tried, cap: capped }, version: _ } = decoded::<Open>(message)?;
    let linked = match &source {
        Source::Queue(Queue::Memory { retention: _ }) | Source::Schedule { cron: _, into: Queue::Memory { retention: _ } } => None,
        Source::Queue(Queue::Postgres { url, name })
        | Source::Schedule { cron: _, into: Queue::Postgres { url, name } }
        | Source::Stream(Stream::Postgres { url, name, app: _, worker: _, from: _ }) => Some((url.as_str(), name.as_str())),
    };
    assert_eq!((linked, stated.map(PositiveDuration::get), tried.get(), capped.get()), (link, timeout, attempts, cap), "message: {message}");
    Ok(())
}

#[rstest]
#[case::bare(r#"{"payload":{"id":"<id>"}}"#, r#"{"id":"<id>"}"#, None, None, &[])]
#[case::full(
    r#"{"payload":{"id":"<id>"},"key":"<id>","delay":"10s","headers":{"traceparent":"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"}}"#,
    r#"{"id":"<id>"}"#,
    Some("<id>"),
    Some(Duration::from_secs(10)),
    &[("traceparent", TRACEPARENT)]
)]
#[case::payload_of_numbers_a_double_would_change(r#"{"payload":[9007199254740993,1.00]}"#, "[9007199254740993,1.00]", None, None, &[])]
fn send_decodes_into_its_payload_key_delay_and_headers(
    #[case] message: &str,
    #[case] payload: &str,
    #[case] key: Option<&str>,
    #[case] delay: Option<Duration>,
    #[case] headers: &[(&str, &str)],
) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let Send { payload: raw, key: dedup, delay: delayed, headers: held } = decoded::<Send>(message)?;
    let want = headers.iter().map(|&(header, text)| (header.to_owned(), text.to_owned())).collect::<BTreeMap<_, _>>();
    assert_eq!((raw.get(), dedup.as_deref(), delayed.map(PositiveDuration::get), held), (payload, key, delay, want), "message: {message}");
    Ok(())
}

#[rstest]
#[case::completed(r#""completed""#, Outcome::Completed)]
#[case::retry_after_a_delay(r#"{"retry":{"delay":"10s"}}"#, Outcome::Retry { delay: PositiveDuration::new(Duration::from_secs(10)) })]
#[case::retry_with_no_delay(r#"{"retry":{}}"#, Outcome::Retry { delay: None })]
#[case::failed(r#""failed""#, Outcome::Failed)]
#[case::diverged(r#""diverged""#, Outcome::Diverged)]
fn complete_decodes_its_outcome(#[case] outcome: &str, #[case] want: Outcome) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let Complete { id, delivery, outcome: got } = decoded::<Complete>(&format!(r#"{{"id":"7","delivery":"8","outcome":{outcome}}}"#))?;
    assert_eq!((id.as_str(), delivery.as_str(), got), ("7", "8", want), "outcome: {outcome}");
    Ok(())
}

#[test]
fn poll_and_stop_decode_their_slots_and_grace() -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let (Poll { slots }, Stop { grace }, bare) = (decoded::<Poll>(r#"{"slots":3}"#)?, decoded::<Stop>(r#"{"grace":"30s"}"#)?, decoded::<Stop>("{}")?);
    assert_eq!((slots, grace.get(), bare.grace.get()), (3, Duration::from_secs(30), Duration::from_secs(8)), "a poll of 3 slots, a stop of 30 s, and one stating no grace");
    Ok(())
}

#[test]
fn calls_decode_each_by_its_one_key() -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let step = decoded::<Call>(r#"{"step":{"id":"7","delivery":"8","name":"charge","result":{"id":"ch_1"}}}"#)?;
    let sleep = decoded::<Call>(r#"{"sleep":{"id":"7","delivery":"8","duration":"1m"}}"#)?;
    let emit = decoded::<Call>(r#"{"emit":{"queue":"uploads","name":"approved","payload":null}}"#)?;
    assert_matches!(step, Call::Step { id, delivery, name, result: Some(result) } if (id.as_str(), delivery.as_str(), name.as_str(), result.get()) == ("7", "8", "charge", r#"{"id":"ch_1"}"#));
    assert_matches!(sleep, Call::Sleep { id: _, delivery: _, duration } if duration.get() == Duration::from_mins(1));
    assert_matches!(emit, Call::Emit { queue, name, payload } if (queue.as_str(), name.as_str(), payload.get()) == ("uploads", "approved", "null"));
    Ok(())
}

#[test]
fn step_decodes_a_result_of_null_apart_from_no_result() -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let null = decoded::<Call>(r#"{"step":{"id":"7","delivery":"8","name":"notify","result":null}}"#)?;
    let absent = decoded::<Call>(r#"{"step":{"id":"7","delivery":"8","name":"notify"}}"#)?;
    assert_matches!(
        (null, absent),
        (Call::Step { id: _, delivery: _, name: _, result: Some(result) }, Call::Step { id: _, delivery: _, name: _, result: None }) if result.get() == "null",
        "a step recording `null`, then one looking its result up"
    );
    Ok(())
}

#[test]
fn schema_states_the_default_and_bounds_of_each_field_an_opening_leaves_out() -> Result<(), Failed> {
    #[derive(Deserialize)]
    struct Defaulted<T> {
        default: T,
    }
    #[derive(Deserialize)]
    struct Retried {
        attempts: u64,
        cap: PositiveDuration,
    }
    #[derive(Deserialize)]
    struct Bounds {
        minimum: u64,
        maximum: u64,
    }
    #[derive(Deserialize)]
    struct Definitions {
        #[serde(rename = "Attempts")]
        attempts: Bounds,
    }
    #[derive(Deserialize)]
    struct OpenFields {
        retry: Defaulted<Retried>,
    }
    #[derive(Deserialize)]
    struct OpenSchema {
        properties: OpenFields,
        #[serde(rename = "$defs")]
        definitions: Definitions,
    }
    #[derive(Deserialize)]
    struct StopFields {
        grace: Defaulted<PositiveDuration>,
    }
    #[derive(Deserialize)]
    struct StopSchema {
        properties: StopFields,
    }
    let open = serde_path_to_error::deserialize::<_, OpenSchema>(serde_json::to_value(schemars::schema_for!(Open))?)?;
    let stop = serde_path_to_error::deserialize::<_, StopSchema>(serde_json::to_value(schemars::schema_for!(Stop))?)?;
    let (retried, bounds) = (open.properties.retry.default, open.definitions.attempts);
    assert_eq!(
        (retried.attempts, [bounds.minimum, bounds.maximum], (retried.cap.get(), stop.properties.grace.default.get())),
        (5, [1, 2_147_483_646], (Duration::from_mins(5), Duration::from_secs(8))),
        "5 attempts of 1 to 2,147,483,646 under a cap of 5 minutes, and a grace of 8 seconds"
    );
    Ok(())
}

#[rstest]
#[case::answer_with_a_field_no_form_holds(r#"{"retry":{"after":"10s"}}"#, |text: &str| decoded::<Outcome>(text).map(drop), &["retry", "after"])]
#[case::answer_retrying_after_no_time(r#"{"retry":{"delay":"0s"}}"#, |text: &str| decoded::<Outcome>(text).map(drop), &["retry", "delay"])]
#[case::send_naming_a_header_twice(r#"{"payload":{},"headers":{"traceparent":"a","traceparent":"b"}}"#, |text: &str| decoded::<Send>(text).map(drop), &["headers"])]
#[case::send_with_a_field_no_send_holds(r#"{"payload":{},"after":"10s"}"#, |text: &str| decoded::<Send>(text).map(drop), &["after"])]
#[case::opening_with_a_cron_beside_its_source(r#"{"source":{"queue":{"store":"memory"}},"cron":"0 3 * * *"}"#, |text: &str| decoded::<Open>(text).map(drop), &["cron"])]
#[case::opening_of_a_bare_store_link(r#"{"source":{"store":"memory"}}"#, |text: &str| decoded::<Open>(text).map(drop), &["source"])]
#[case::opening_of_a_store_no_queue_reads(r#"{"source":{"queue":{"store":"valkey"}}}"#, |text: &str| decoded::<Open>(text).map(drop), &["source", "queue", "store"])]
#[case::opening_of_a_schedule_with_an_empty_list_element(
    r#"{"source":{"schedule":{"cron":"0,,5 3 * * *","into":{"store":"memory"}}}}"#,
    |text: &str| decoded::<Open>(text).map(drop),
    &["source", "schedule", "cron"]
)]
#[case::opening_of_a_stream_without_its_worker(
    r#"{"source":{"stream":{"store":"postgres","url":"postgres://db/a","name":"a","app":"api"}}}"#,
    |text: &str| decoded::<Open>(text).map(drop),
    &["source", "stream"]
)]
#[case::opening_retrying_by_a_backoff(r#"{"source":{"queue":{"store":"memory"}},"retry":{"backoff":"exponential"}}"#, |text: &str| decoded::<Open>(text).map(drop), &["retry", "backoff"])]
#[case::opening_of_no_attempts(r#"{"source":{"queue":{"store":"memory"}},"retry":{"attempts":0}}"#, |text: &str| decoded::<Open>(text).map(drop), &["retry", "attempts"])]
#[case::opening_of_attempts_past_the_most(r#"{"source":{"queue":{"store":"memory"}},"retry":{"attempts":2147483647}}"#, |text: &str| decoded::<Open>(text).map(drop), &["retry", "attempts"])]
#[case::opening_timed_out_after_no_time(r#"{"source":{"queue":{"store":"memory"}},"timeout":"0s"}"#, |text: &str| decoded::<Open>(text).map(drop), &["timeout"])]
#[case::opening_timed_out_below_zero(r#"{"source":{"queue":{"store":"memory"}},"timeout":"-1ns"}"#, |text: &str| decoded::<Open>(text).map(drop), &["timeout"])]
#[case::opening_timed_out_by_a_part_of_a_microsecond(r#"{"source":{"queue":{"store":"memory"}},"timeout":"1ns"}"#, |text: &str| decoded::<Open>(text).map(drop), &["timeout"])]
#[case::opening_timed_out_in_months(r#"{"source":{"queue":{"store":"memory"}},"timeout":"1mo"}"#, |text: &str| decoded::<Open>(text).map(drop), &["timeout"])]
#[case::opening_timed_out_with_no_unit(r#"{"source":{"queue":{"store":"memory"}},"timeout":"10"}"#, |text: &str| decoded::<Open>(text).map(drop), &["timeout"])]
#[case::poll_of_slots_past_its_range(r#"{"slots":65536}"#, |text: &str| decoded::<Poll>(text).map(drop), &["slots"])]
#[case::stop_with_a_field_it_lacks(r#"{"grace":"30s","timeout":"1m"}"#, |text: &str| decoded::<Stop>(text).map(drop), &["timeout"])]
#[case::wait_stating_no_timeout(r#"{"wait":{"id":"7","delivery":"8","name":"approved"}}"#, |text: &str| decoded::<Call>(text).map(drop), &["wait"])]
fn message_outside_its_form_is_refused_at_its_field(#[case] message: &str, #[case] decode: fn(&str) -> Result<(), serde_path_to_error::Error<serde_json::Error>>, #[case] path: &[&str]) {
    fn keys(walked: &Path) -> Option<Vec<&str>> {
        walked
            .iter()
            .map(|segment| match segment {
                Segment::Map { key } | Segment::Enum { variant: key } => Some(key.as_str()),
                Segment::Seq { index: _ } | Segment::Unknown => None,
            })
            .collect()
    }
    let got = decode(message);
    assert_matches!(&got, Err(error) if keys(error.path()).as_deref() == Some(path) && error.inner().classify() == Category::Data, "message: {message}");
}

// --- [ENCODE]

#[test]
fn work_writes_its_envelope_with_its_payload_as_sent_and_its_instant_to_the_nanosecond() -> Result<(), Failed> {
    let work = Answer::Work(Envelope {
        lease: lease(),
        enqueued: Timestamp::constant(1_795_489_200, 123_456_789),
        headers: BTreeMap::from([("traceparent".to_owned(), TRACEPARENT.to_owned())]),
        payload: decoded("[9007199254740993,1.00]")?,
    });
    assert_snapshot!(serde_json::to_string_pretty(&work)?, @r#"
    {
      "work": {
        "id": "9007199254740993",
        "delivery": "01a2127a-5c3e-7c01-9d6f-2f1b3c4d5e6f",
        "attempt": 2,
        "enqueued": "2026-11-24T03:00:00.123456789Z",
        "headers": {
          "traceparent": "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
        },
        "payload": [9007199254740993,1.00]
      }
    }
    "#);
    Ok(())
}

#[test]
fn cancel_names_its_delivery_and_its_reason() -> Result<(), Failed> {
    assert_snapshot!(serde_json::to_string_pretty(&Answer::Cancel(Cancel { lease: lease(), reason: Reason::Lost }))?, @r#"
    {
      "cancel": {
        "id": "9007199254740993",
        "delivery": "01a2127a-5c3e-7c01-9d6f-2f1b3c4d5e6f",
        "attempt": 2,
        "reason": "lost"
      }
    }
    "#);
    Ok(())
}

#[test]
fn shutdown_is_the_one_word_of_its_answer() -> Result<(), Failed> {
    assert_snapshot!(serde_json::to_string(&Answer::Shutdown)?, @r#""shutdown""#);
    Ok(())
}

#[test]
fn replies_answer_each_call_under_its_key() -> Result<(), Failed> {
    let replies = vec![
        Reply::Step { result: Some(decoded(r#"{"id":"ch_1"}"#)?) },
        Reply::Step { result: None },
        Reply::Step { result: Some(decoded("null")?) },
        Reply::Sleep(false),
        Reply::Wait(Some(Waited::Event(decoded(r#"{"by":"ana"}"#)?))),
        Reply::Wait(Some(Waited::Timeout)),
        Reply::Wait(None),
        Reply::Emit(1),
        Reply::Key("054f0f7a-ddbd-c885-6ad0-180970057f4e".to_owned()),
    ];
    assert_snapshot!(serde_json::to_string_pretty(&replies)?, @r#"
    [
      {
        "step": {
          "result": {"id":"ch_1"}
        }
      },
      {
        "step": {}
      },
      {
        "step": {
          "result": null
        }
      },
      {
        "sleep": false
      },
      {
        "wait": {
          "event": {"by":"ana"}
        }
      },
      {
        "wait": "timeout"
      },
      {
        "wait": null
      },
      {
        "emit": 1
      },
      {
        "key": "054f0f7a-ddbd-c885-6ad0-180970057f4e"
      }
    ]
    "#);
    Ok(())
}
