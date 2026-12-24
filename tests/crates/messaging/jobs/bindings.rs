use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use insta::assert_snapshot;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::error::Category;
use zirbana_jobs::bindings::{Request, Source, WorkerOptions};
use zirbana_jobs::{
    Cancellation, CancellationReason, Completion, DeadLetter, DeadLetterCause, Envelope, InitialPosition, Lease, MissedTimes, Outcome, PositiveDuration, Replay, RetryPolicy, Shutdown, StreamOrigin,
    WorkerConfig, WorkerEvent,
};
use zirbana_jobs_tests::{Failed, decoded};

// --- [VALUES] --------------------------------------------------------------------------

const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

// --- [FIXTURES] ------------------------------------------------------------------------

fn lease() -> Lease { Lease { id: "9007199254740993".to_owned(), delivery: "01a2127a-5c3e-7c01-9d6f-2f1b3c4d5e6f".to_owned(), attempt: const { NonZero::new(2).unwrap() } } }

fn refused<T: serde::de::DeserializeOwned>(text: &str) -> Result<(), serde_path_to_error::Error<serde_json::Error>> { decoded::<T>(text).map(drop) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DECODING]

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

#[test]
fn an_opening_keeps_its_defaults_apart_from_the_settings_it_states() -> Result<(), Failed> {
    let bare = decoded::<WorkerOptions>(r#"{"source":{"queue":{"url":"postgres://db/media","name":"uploads"}}}"#)?.worker;
    let full = decoded::<WorkerOptions>(
        r#"{"source":{"queue":{"url":"postgres://db/media","name":"uploads"}},"worker":{"lease":"4s","poll_interval":"20ms","timeout":"2m",
            "retry":{"attempts":3,"cap":"90s","initial":"8s","jitter":true},"version":"build-7","schedule":{"cron":"0 3 * * *","name":"digest","missed":"all"}}}"#,
    )?
    .worker;
    let settings = |WorkerConfig { timeout, retry: RetryPolicy { attempts, cap, initial, jitter }, version, lease, poll_interval, .. }: &WorkerConfig| {
        (timeout.map(PositiveDuration::get), (attempts.get(), cap.get(), initial.get(), *jitter), version.clone(), lease.get(), poll_interval.get())
    };
    assert_eq!(settings(&bare), (None, (5, Duration::from_mins(5), Duration::from_secs(1), false), None, Duration::from_secs(30), Duration::from_secs(1)), "a bare worker uses the SDK defaults");
    let stated = (Some(Duration::from_mins(2)), (3, Duration::from_secs(90), Duration::from_secs(8), true), Some("build-7".to_owned()), Duration::from_secs(4), Duration::from_millis(20));
    assert_eq!(settings(&full), stated, "an explicit opening overrides its defaults");
    assert_matches!((bare.schedule, full.schedule), (None, Some(schedule)) if (schedule.cron.to_string().as_str(), schedule.name.as_str(), schedule.missed) == ("0 3 * * *", "digest", MissedTimes::All));
    Ok(())
}

#[test]
fn a_source_names_its_queue_or_the_group_and_start_position_of_its_stream() -> Result<(), Failed> {
    let queue = decoded::<WorkerOptions>(r#"{"source":{"queue":{"url":"postgres://media@db:5432/media","pool_url":"postgres://media@db:6432/media","name":"uploads"}}}"#)?;
    let stream = |from| decoded::<WorkerOptions>(&format!(r#"{{"source":{{"stream":{{"url":"postgres://db/activity","name":"changes","group":"api/feed"{from}}}}}}}"#));
    assert_matches!(
        queue.source,
        Source::Queue { url, pool_url: Some(pool), name } if (url.as_str(), pool.as_str(), name.as_str()) == ("postgres://media@db:5432/media", "postgres://media@db:6432/media", "uploads")
    );
    let read = |source| match source {
        Source::Stream { url, pool_url: None, name, group, from } => Some((url, name, group, from)),
        _ => None,
    };
    let expected = |from| Some(("postgres://db/activity".to_owned(), "changes".to_owned(), "api/feed".to_owned(), from));
    assert_eq!(
        [read(stream("")?.source), read(stream(r#","from":"end""#)?.source)],
        [expected(InitialPosition::Start), expected(InitialPosition::End)],
        "the stream default resumes from the head, with an explicit tail position available"
    );
    Ok(())
}

#[rstest]
#[case::completed(r#""completed""#, Outcome::Completed)]
#[case::retry_after_a_delay(r#"{"retry":{"delay":"10s"}}"#, Outcome::Retry { delay: PositiveDuration::new(Duration::from_secs(10)) })]
#[case::retry_with_no_delay(r#"{"retry":{}}"#, Outcome::Retry { delay: None })]
#[case::failed(r#""failed""#, Outcome::Failed)]
#[case::diverged(r#""diverged""#, Outcome::Diverged)]
fn complete_decodes_its_outcome(#[case] outcome: &str, #[case] want: Outcome) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let Completion { id, delivery, outcome: got } = decoded::<Completion>(&format!(r#"{{"id":"7","delivery":"8","outcome":{outcome}}}"#))?;
    assert_eq!((id.as_str(), delivery.as_str(), got), ("7", "8", want), "outcome: {outcome}");
    Ok(())
}

#[test]
fn each_request_decodes_by_its_one_key() -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let completed = decoded::<Request>(r#"{"complete":{"id":"7","delivery":"8","outcome":"completed"}}"#)?;
    let (stated, bare) = (decoded::<Request>(r#"{"shutdown":{"grace_period":"30s"}}"#)?, decoded::<Request>(r#"{"shutdown":{}}"#)?);
    assert_matches!(completed, Request::Complete(Completion { id, delivery, outcome: Outcome::Completed }) if (id.as_str(), delivery.as_str()) == ("7", "8"));
    assert_matches!((stated, bare), (Request::Shutdown(stated), Request::Shutdown(bare)) if (stated.grace_period.get(), bare.grace_period.get()) == (Duration::from_secs(30), Duration::from_secs(8)));
    Ok(())
}

#[test]
fn published_schema_advertises_the_retry_contract_and_shutdown_default() {
    let open = schemars::schema_for!(WorkerOptions);
    let stop = schemars::schema_for!(Shutdown);
    let retry = open.as_value().pointer("/$defs/WorkerConfig/properties/retry/default");
    let document = open.as_value();
    let dereference = |schema: &serde_json::Value| schema.get("$ref").and_then(serde_json::Value::as_str).and_then(|reference| document.pointer(reference.trim_start_matches('#')));
    let attempts = document.pointer("/$defs/WorkerConfig/properties/retry").and_then(dereference).and_then(|inputs| inputs.pointer("/properties/attempts"));
    assert_eq!(retry, Some(&serde_json::json!({"attempts":5,"cap":"PT5M","initial":"PT1S","jitter":false})), "SDKs can obtain the same retry defaults exposed by an omitted declaration");
    assert_eq!(attempts.and_then(|schema| schema.get("minimum")).and_then(serde_json::Value::as_f64), Some(1.0), "a job has at least one attempt");
    assert_eq!(stop.as_value().pointer("/properties/grace_period/default"), Some(&serde_json::json!("PT8S")), "the schema publishes the default shutdown grace");
}

#[rstest]
#[case::answer_with_a_field_no_form_holds(r#"{"retry":{"after":"10s"}}"#, refused::<Outcome>, &["retry", "after"], "unknown field")]
#[case::answer_retrying_after_no_time(r#"{"retry":{"delay":"0s"}}"#, refused::<Outcome>, &["retry", "delay"], "is not above zero")]
#[case::opening_with_a_cron_beside_its_source(r#"{"source":{"queue":{"url":"postgres://db/media","name":"uploads"}},"cron":"0 3 * * *"}"#, refused::<WorkerOptions>, &["cron"], "unknown field")]
#[case::opening_of_no_known_source(r#"{"source":{"store":"postgres"}}"#, refused::<WorkerOptions>, &["source"], "unknown variant")]
#[case::opening_of_a_schedule_with_an_empty_list_element(
    r#"{"source":{"queue":{"url":"postgres://db/media","name":"uploads"}},"worker":{"schedule":{"cron":"0,,5 3 * * *"}}}"#,
    refused::<WorkerOptions>,
    &["worker", "schedule", "cron"], "cron expression `0,,5 3 * * *` is refused"
)]
#[case::opening_of_a_stream_without_its_group(
    r#"{"source":{"stream":{"url":"postgres://db/a","name":"a"}}}"#,
    refused::<WorkerOptions>,
    &["source", "stream"], "missing field `group`"
)]
#[case::opening_retrying_by_a_backoff(r#"{"source":{"queue":{"url":"postgres://db/media","name":"uploads"}},"worker":{"retry":{"backoff":"exponential"}}}"#, refused::<WorkerOptions>, &["worker", "retry", "backoff"], "unknown field")]
#[case::opening_of_no_attempts(r#"{"source":{"queue":{"url":"postgres://db/media","name":"uploads"}},"worker":{"retry":{"attempts":0}}}"#, refused::<WorkerOptions>, &["worker", "retry", "attempts"], "expected a nonzero u32")]
#[case::opening_timed_out_after_no_time(r#"{"source":{"queue":{"url":"postgres://db/media","name":"uploads"}},"worker":{"timeout":"0s"}}"#, refused::<WorkerOptions>, &["worker", "timeout"], "is not above zero")]
#[case::opening_timed_out_below_zero(r#"{"source":{"queue":{"url":"postgres://db/media","name":"uploads"}},"worker":{"timeout":"-1ns"}}"#, refused::<WorkerOptions>, &["worker", "timeout"], "is not above zero")]
#[case::opening_timed_out_by_a_part_of_a_microsecond(r#"{"source":{"queue":{"url":"postgres://db/media","name":"uploads"}},"worker":{"timeout":"1ns"}}"#, refused::<WorkerOptions>, &["worker", "timeout"], "holds a part of a microsecond")]
#[case::opening_timed_out_in_months(r#"{"source":{"queue":{"url":"postgres://db/media","name":"uploads"}},"worker":{"timeout":"1mo"}}"#, refused::<WorkerOptions>, &["worker", "timeout"], "has no fixed length")]
#[case::opening_timed_out_with_no_unit(r#"{"source":{"queue":{"url":"postgres://db/media","name":"uploads"}},"worker":{"timeout":"10"}}"#, refused::<WorkerOptions>, &["worker", "timeout"], "duration")]
#[case::stop_with_a_field_it_lacks(r#"{"grace_period":"30s","timeout":"1m"}"#, refused::<Shutdown>, &["timeout"], "unknown field")]
fn message_outside_its_form_is_refused_at_its_field(
    #[case] message: &str,
    #[case] decode: fn(&str) -> Result<(), serde_path_to_error::Error<serde_json::Error>>,
    #[case] path: &[&str],
    #[case] cause: &str,
) {
    let got = decode(message);
    let expected_path = path.join(".");
    assert_matches!(
        &got,
        Err(error) if error.path().to_string() == expected_path
            && error.inner().classify() == Category::Data
            && error.inner().to_string().contains(cause),
        "message {message} must be refused at {expected_path} for {cause}",
    );
}

// --- [ENCODING]

#[test]
fn queue_and_stream_evidence_keep_the_original_payload_and_their_own_metadata() -> Result<(), Failed> {
    let envelope = Envelope {
        lease: lease(),
        enqueued: Timestamp::constant(1_795_489_200, 123_456_789),
        position: None,
        headers: BTreeMap::from([("traceparent".to_owned(), TRACEPARENT.to_owned())]),
        payload: decoded("[9007199254740993,1.00]")?,
    };
    assert_snapshot!(serde_json::to_string_pretty(&WorkerEvent::Work(envelope.clone()))?, @r#"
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
    let stream = WorkerEvent::Work(Envelope { position: Some(17), ..envelope });
    assert_eq!(serde_json::to_value(stream)?.pointer("/work/position").and_then(serde_json::Value::as_i64), Some(17), "a stream recipient can resume at the delivered position");

    let queue = DeadLetter {
        id: "job-73".to_owned(),
        attempt: const { NonZero::new(2).unwrap() },
        cause: DeadLetterCause::Attempts,
        enqueued: Timestamp::constant(1_795_489_200, 0),
        finished: Timestamp::constant(1_795_489_201, 0),
        headers: BTreeMap::from([("dead".to_owned(), "supplied".to_owned())]),
        payload: decoded("[9007199254740993,1.00]")?,
        stream: None,
    };
    assert_eq!(
        serde_json::to_string(&queue)?,
        r#"{"id":"job-73","attempt":2,"cause":"attempts","enqueued":"2026-11-24T03:00:00Z","finished":"2026-11-24T03:00:01Z","headers":{"dead":"supplied"},"payload":[9007199254740993,1.00]}"#,
        "queue letters preserve the sender's original bytes and headers",
    );
    let failed = DeadLetter { cause: DeadLetterCause::Diverged, stream: Some(StreamOrigin { group: "api/feed".to_owned(), position: 17 }), ..queue };
    let wire = serde_json::to_value(failed)?;
    assert_eq!(
        (wire.get("cause"), wire.get("stream")),
        (Some(&serde_json::json!("diverged")), Some(&serde_json::json!({"group":"api/feed","position":17}))),
        "stream letters name the failed consumer and position"
    );
    Ok(())
}

#[test]
fn cancel_names_its_delivery_and_its_reason() -> Result<(), Failed> {
    assert_snapshot!(serde_json::to_string_pretty(&WorkerEvent::Cancel(Cancellation { lease: lease(), reason: CancellationReason::Lost }))?, @r#"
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
    assert_eq!(serde_json::to_string(&WorkerEvent::Shutdown)?, r#""shutdown""#, "a shutdown is a protocol terminal answer");
    Ok(())
}

#[test]
fn a_replay_distinguishes_success_absence_and_an_active_deduplication_key() -> Result<(), Failed> {
    assert_eq!(serde_json::to_string(&[Replay::Queued, Replay::Unavailable, Replay::KeyInUse])?, r#"["queued","unavailable","key_in_use"]"#);
    Ok(())
}
