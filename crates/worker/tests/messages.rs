use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::Timestamp;
use rstest::rstest;
use serde::Deserialize;
use serde_json::Value;
use serde_json::error::Category;
use serde_json::value::RawValue;
use serde_path_to_error::{Path, Segment};
use zirbana_worker::{Envelope, Message, Open, Outcome, Poll, Queue, Reason, Retry, Shutdown, Source, Time};

use crate::decoded;

// --- [CONSTANTS] -----------------------------------------------------------------------

const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Encoded(#[from] serde_json::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECODE]

#[rstest]
#[case::iso_8601(r#""PT10S""#, Duration::from_secs(10))]
#[case::units_together(r#""1h 30m""#, Duration::from_mins(90))]
#[case::one_microsecond(r#""1us""#, Duration::from_micros(1))]
#[case::days_of_24_hours(r#""2d""#, Duration::from_hours(48))]
fn time_reads_the_document_grammar_of_a_length_above_zero(#[case] text: &str, #[case] want: Duration) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    assert_eq!(decoded::<Time>(text)?.get(), want, "time: {text}");
    Ok(())
}

#[test]
fn time_built_in_rust_holds_no_zero_and_no_part_of_a_microsecond() {
    assert_matches!(Time::new(Duration::ZERO), None);
    assert_matches!(Time::new(Duration::new(1, 1)), None);
    assert_eq!(Time::new(Duration::from_micros(1)).map(Time::get), Some(Duration::from_micros(1)));
}

#[rstest]
#[case::bare(include_str!("messages/open-bare.json"), None, None, 5, Duration::from_mins(5))]
#[case::full(include_str!("messages/open-full.json"), None, Some(Duration::from_mins(2)), 3, Duration::from_secs(90))]
#[case::postgres(include_str!("messages/open-postgres.json"), Some(("postgres://media@db:5432/media", "uploads")), None, 5, Duration::from_mins(5))]
#[case::most_attempts_with_no_cap(r#"{"source":{"queue":{"store":"memory"}},"retry":{"attempts":2147483646}}"#, None, None, 2_147_483_646, Duration::from_mins(5))]
fn worker_opens_from_its_message_with_the_defaults_of_what_it_leaves_out(
    #[case] message: &str,
    #[case] link: Option<(&str, &str)>,
    #[case] timeout: Option<Duration>,
    #[case] attempts: u32,
    #[case] cap: Duration,
) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let Open { source, timeout: stated, retry: Retry { attempts: tried, cap: capped } } = decoded::<Open>(message)?;
    let linked = match &source {
        Source::Queue(Queue::Memory) | Source::Schedule { cron: _, into: Queue::Memory } => None,
        Source::Queue(Queue::Postgres { url, name }) | Source::Schedule { cron: _, into: Queue::Postgres { url, name } } => Some((url.as_str(), name.as_str())),
    };
    assert_eq!((linked, stated.map(Time::get), tried.get(), capped.get()), (link, timeout, attempts, cap), "message: {message}");
    Ok(())
}

#[rstest]
#[case::bare(include_str!("messages/send-bare.json"), r#"{ "id": "<id>" }"#, None, None, &[])]
#[case::full(include_str!("messages/send-full.json"), r#"{ "id": "<id>" }"#, Some("<id>"), Some(Duration::from_secs(10)), &[("traceparent", TRACEPARENT)])]
#[case::payload_of_numbers_a_double_would_change(r#"{"payload":[9007199254740993,1.00]}"#, "[9007199254740993,1.00]", None, None, &[])]
fn send_decodes_into_its_payload_key_delay_and_headers(
    #[case] message: &str,
    #[case] payload: &str,
    #[case] key: Option<&str>,
    #[case] delay: Option<Duration>,
    #[case] headers: &[(&str, &str)],
) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let Message { payload: raw, key: dedup, delay: delayed, headers: held } = decoded::<Message>(message)?;
    let want = headers.iter().map(|&(header, text)| (header.to_owned(), text.to_owned())).collect::<BTreeMap<_, _>>();
    assert_eq!((raw.get(), dedup.as_deref(), delayed.map(Time::get), held), (payload, key, delay, want), "message: {message}");
    Ok(())
}

#[rstest]
#[case::completed(include_str!("messages/completed.json"), Outcome::Completed)]
#[case::retry_after_a_delay(include_str!("messages/retry-after-a-delay.json"), Outcome::Retry { delay: Time::new(Duration::from_secs(10)) })]
#[case::retry_with_no_delay(include_str!("messages/retry-with-no-delay.json"), Outcome::Retry { delay: None })]
#[case::failed(include_str!("messages/failed.json"), Outcome::Failed)]
#[case::diverged(include_str!("messages/diverged.json"), Outcome::Diverged)]
fn handler_answer_decodes_from_its_message(#[case] message: &str, #[case] want: Outcome) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    assert_eq!(decoded::<Outcome>(message)?, want, "message: {message}");
    Ok(())
}

#[rstest]
#[case::asked(include_str!("messages/shutdown-asked.json"), Duration::from_secs(30))]
#[case::no_grace("{}", Duration::from_secs(8))]
fn shutdown_asked_decodes_into_its_grace(#[case] message: &str, #[case] grace: Duration) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    assert_eq!(decoded::<Shutdown>(message)?.grace.get(), grace, "message: {message}");
    Ok(())
}

#[rstest]
#[case::answer_with_a_field_no_form_holds(r#"{"retry":{"after":"10s"}}"#, |text: &str| decoded::<Outcome>(text).map(drop), &["retry", "after"])]
#[case::answer_retrying_after_no_time(r#"{"retry":{"delay":"0s"}}"#, |text: &str| decoded::<Outcome>(text).map(drop), &["retry", "delay"])]
#[case::send_naming_a_header_twice(
    r#"{"payload":{},"headers":{"traceparent":"a","traceparent":"b"}}"#,
    |text: &str| decoded::<Message>(text).map(drop),
    &["headers"]
)]
#[case::send_with_a_field_no_send_holds(r#"{"payload":{},"after":"10s"}"#, |text: &str| decoded::<Message>(text).map(drop), &["after"])]
#[case::opening_with_a_cron_beside_its_source(
    r#"{"source":{"queue":{"store":"memory"}},"cron":"0 3 * * *"}"#,
    |text: &str| decoded::<Open>(text).map(drop),
    &["cron"]
)]
#[case::opening_of_a_bare_store_link(r#"{"source":{"store":"memory"}}"#, |text: &str| decoded::<Open>(text).map(drop), &["source"])]
#[case::opening_of_a_store_no_queue_reads(r#"{"source":{"queue":{"store":"valkey"}}}"#, |text: &str| decoded::<Open>(text).map(drop), &["source", "queue", "store"])]
#[case::opening_of_a_postgres_link_with_a_cron(
    r#"{"source":{"queue":{"store":"postgres","url":"postgres://db/media","name":"uploads","cron":"0 3 * * *"}}}"#,
    |text: &str| decoded::<Open>(text).map(drop),
    &["source", "queue"]
)]
#[case::opening_retrying_by_a_backoff(
    r#"{"source":{"queue":{"store":"memory"}},"retry":{"backoff":"exponential"}}"#,
    |text: &str| decoded::<Open>(text).map(drop),
    &["retry", "backoff"]
)]
#[case::opening_of_no_attempts(r#"{"source":{"queue":{"store":"memory"}},"retry":{"attempts":0}}"#, |text: &str| decoded::<Open>(text).map(drop), &["retry", "attempts"])]
#[case::opening_of_attempts_past_the_most(
    r#"{"source":{"queue":{"store":"memory"}},"retry":{"attempts":2147483647}}"#,
    |text: &str| decoded::<Open>(text).map(drop),
    &["retry", "attempts"]
)]
#[case::opening_timed_out_after_no_time(r#"{"source":{"queue":{"store":"memory"}},"timeout":"0s"}"#, |text: &str| decoded::<Open>(text).map(drop), &["timeout"])]
#[case::opening_timed_out_below_zero(r#"{"source":{"queue":{"store":"memory"}},"timeout":"-1ns"}"#, |text: &str| decoded::<Open>(text).map(drop), &["timeout"])]
#[case::opening_timed_out_by_a_part_of_a_microsecond(r#"{"source":{"queue":{"store":"memory"}},"timeout":"1ns"}"#, |text: &str| decoded::<Open>(text).map(drop), &["timeout"])]
#[case::opening_timed_out_in_months(r#"{"source":{"queue":{"store":"memory"}},"timeout":"1mo"}"#, |text: &str| decoded::<Open>(text).map(drop), &["timeout"])]
#[case::opening_timed_out_with_no_unit(r#"{"source":{"queue":{"store":"memory"}},"timeout":"10"}"#, |text: &str| decoded::<Open>(text).map(drop), &["timeout"])]
#[case::shutdown_with_a_field_it_lacks(r#"{"grace":"30s","timeout":"1m"}"#, |text: &str| decoded::<Shutdown>(text).map(drop), &["timeout"])]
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

#[rstest]
#[case::work(
    Poll::Work(Envelope {
        id: "9007199254740993".to_owned(),
        delivery: "01a2127a-5c3e-7c01-9d6f-2f1b3c4d5e6f".to_owned(),
        attempt: const { NonZero::new(2).unwrap() },
        enqueued: Timestamp::constant(1_795_489_200, 0),
        headers: BTreeMap::from([("traceparent".to_owned(), TRACEPARENT.to_owned())]),
        payload: decoded(r#"{"id":"<id>"}"#)?,
    }),
    include_str!("messages/work.json"),
)]
#[case::cancel_by_shutdown(Poll::Cancel { id: "9007199254740993".to_owned(), reason: Reason::Shutdown }, include_str!("messages/cancel-by-shutdown.json"))]
#[case::cancel_by_timeout(Poll::Cancel { id: "1732406400000-0".to_owned(), reason: Reason::Timeout }, include_str!("messages/cancel-by-timeout.json"))]
#[case::shutdown(Poll::Shutdown, include_str!("messages/shutdown.json"))]
fn poll_result_encodes_as_its_message(#[case] poll: Poll, #[case] message: &str) -> Result<(), Failure> {
    assert_eq!(serde_json::to_value(&poll)?, decoded::<Value>(message)?, "message: {message}");
    Ok(())
}

#[test]
fn work_writes_its_payload_as_sent_and_its_instant_to_the_nanosecond() -> Result<(), Failure> {
    #[derive(Debug, Deserialize)]
    struct Written<'text> {
        #[serde(borrow)]
        work: Fields<'text>,
    }
    #[derive(Debug, Deserialize)]
    struct Fields<'text> {
        enqueued: &'text str,
        #[serde(borrow)]
        payload: &'text RawValue,
    }
    let work = Poll::Work(Envelope {
        id: "1732406400000-0".to_owned(),
        delivery: "1".to_owned(),
        attempt: NonZero::<u32>::MIN,
        enqueued: Timestamp::constant(1_795_489_200, 123_456_789),
        headers: BTreeMap::new(),
        payload: decoded("[9007199254740993,1.00]")?,
    });
    let encoded = serde_json::to_string(&work)?;
    let Written { work: Fields { enqueued, payload } } = decoded::<Written<'_>>(&encoded)?;
    assert_eq!((enqueued, payload.get()), ("2026-11-24T03:00:00.123456789Z", "[9007199254740993,1.00]"), "encoded: {encoded}");
    Ok(())
}
