use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use insta::assert_snapshot;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::error::Category;
use zirbana_jobs::bindings::{Queue, Source, Stream, WorkerOptions};
use zirbana_jobs::dead_letters::{DeadLetterCause, Replay};
use zirbana_jobs::{
    Cancellation, CancellationReason, Completion, DeadLetter, Envelope, HandlerRequest, HandlerResponse, InitialPosition, Lease, NewJob, Outcome, Poll, PositiveDuration, RetryPolicy, Shutdown,
    SignalResult, StreamOrigin, WorkerConfig, WorkerEvent,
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
fn queue_opening_preserves_retention_version_and_retry_defaults() -> Result<(), Failed> {
    let bare = decoded::<WorkerOptions>(r#"{"source":{"queue":{"store":"memory"}}}"#)?;
    let full =
        decoded::<WorkerOptions>(r#"{"source":{"queue":{"store":"memory","retention":"2d"}},"timeout":"2m","retry":{"attempts":3,"cap":"90s","initial":"8s","jitter":true},"version":"build-7"}"#)?;
    assert_matches!(bare.source, Source::Queue(Queue::Memory { retention }) if retention.get() == Duration::from_hours(168));
    assert_matches!(full.source, Source::Queue(Queue::Memory { retention }) if retention.get() == Duration::from_hours(48));
    let settings =
        |timeout: Option<PositiveDuration>, RetryPolicy { attempts, cap, initial, jitter }: RetryPolicy| (timeout.map(PositiveDuration::get), attempts.get(), cap.get(), initial.get(), jitter);
    assert_eq!(settings(bare.timeout, bare.retry), (None, 5, Duration::from_mins(5), Duration::from_secs(1), false), "a bare worker uses the SDK defaults");
    assert_eq!(settings(full.timeout, full.retry), (Some(Duration::from_mins(2)), 3, Duration::from_secs(90), Duration::from_secs(8), true), "an explicit opening overrides its defaults");
    assert_eq!((bare.version.as_deref(), full.version.as_deref()), (None, Some("build-7")), "the journal version survives opening");
    let config = decoded::<WorkerConfig>(r#"{"lease":"4s","poll_interval":"20ms","timeout":"1s","retry":{"attempts":2},"version":"release-4"}"#)?;
    assert_eq!(
        (config.lease.map(PositiveDuration::get), config.poll_interval.map(PositiveDuration::get), config.timeout.map(PositiveDuration::get), config.retry.attempts.get(), config.version.as_deref()),
        (Some(Duration::from_secs(4)), Some(Duration::from_millis(20)), Some(Duration::from_secs(1)), 2, Some("release-4")),
        "worker configuration preserves each independently declared timing and version",
    );
    Ok(())
}

#[test]
fn postgres_sources_distinguish_queue_home_stream_owner_and_start_position() -> Result<(), Failed> {
    let queue = decoded::<WorkerOptions>(r#"{"source":{"queue":{"store":"postgres","url":"postgres://media@db:5432/media","name":"uploads"}}}"#)?;
    let stream = |from| decoded::<WorkerOptions>(&format!(r#"{{"source":{{"stream":{{"store":"postgres","url":"postgres://db/activity","name":"changes","app":"api","worker":"feed"{from}}}}}}}"#));
    let initial = stream("")?;
    let tail = stream(r#","from":"end""#)?;
    assert_matches!(
        queue.source,
        Source::Queue(Queue::Postgres { url, name }) if (url.as_str(), name.as_str()) == ("postgres://media@db:5432/media", "uploads")
    );
    let read = |source| match source {
        Source::Stream(Stream::Postgres { url, name, app, worker, from }) => Some((url, name, app, worker, from)),
        _ => None,
    };
    let expected = |from| Some(("postgres://db/activity".to_owned(), "changes".to_owned(), "api".to_owned(), "feed".to_owned(), from));
    assert_eq!(
        [read(initial.source), read(tail.source)],
        [expected(InitialPosition::Start), expected(InitialPosition::End)],
        "the stream default resumes from the head, with an explicit tail position available"
    );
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
    let NewJob { payload: raw, key: dedup, delay: delayed, headers: held } = decoded::<NewJob>(message)?;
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
    let Completion { id, delivery, outcome: got } = decoded::<Completion>(&format!(r#"{{"id":"7","delivery":"8","outcome":{outcome}}}"#))?;
    assert_eq!((id.as_str(), delivery.as_str(), got), ("7", "8", want), "outcome: {outcome}");
    Ok(())
}

#[test]
fn poll_and_stop_decode_their_slots_and_grace() -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let (Poll { slots }, Shutdown { grace_period }, bare) = (decoded::<Poll>(r#"{"slots":3}"#)?, decoded::<Shutdown>(r#"{"grace_period":"30s"}"#)?, decoded::<Shutdown>("{}")?);
    assert_eq!((slots, grace_period.get(), bare.grace_period.get()), (3, Duration::from_secs(30), Duration::from_secs(8)), "a poll of 3 slots, a stop of 30 s, and one stating no grace");
    Ok(())
}

#[test]
fn calls_decode_each_by_its_one_key() -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let step = decoded::<HandlerRequest>(r#"{"step":{"id":"7","delivery":"8","name":"charge","result":{"id":"ch_1"}}}"#)?;
    let sleep = decoded::<HandlerRequest>(r#"{"sleep":{"id":"7","delivery":"8","duration":"1m"}}"#)?;
    let signal = decoded::<HandlerRequest>(r#"{"signal":{"queue":"uploads","name":"approved","payload":null}}"#)?;
    let wait = decoded::<HandlerRequest>(r#"{"wait":{"id":"7","delivery":"8","name":"settled","timeout":"20s"}}"#)?;
    let key = decoded::<HandlerRequest>(r#"{"key":{"id":"7","name":"notification"}}"#)?;
    assert_matches!(
        step,
        HandlerRequest::Step { id, delivery, name, result: Some(result) }
            if (id.as_str(), delivery.as_str(), name.as_str(), result.get()) == ("7", "8", "charge", r#"{"id":"ch_1"}"#)
    );
    assert_matches!(sleep, HandlerRequest::Sleep { id, delivery, duration } if (id.as_str(), delivery.as_str(), duration.get()) == ("7", "8", Duration::from_mins(1)));
    assert_matches!(signal, HandlerRequest::Signal { queue, name, payload } if (queue.as_str(), name.as_str(), payload.get()) == ("uploads", "approved", "null"));
    assert_matches!(wait, HandlerRequest::Wait { id, delivery, name, timeout } if (id.as_str(), delivery.as_str(), name.as_str(), timeout.get()) == ("7", "8", "settled", Duration::from_secs(20)));
    assert_matches!(key, HandlerRequest::Key { id, name } if (id.as_str(), name.as_str()) == ("7", "notification"));
    Ok(())
}

#[test]
fn step_decodes_a_result_of_null_apart_from_no_result() -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let null = decoded::<HandlerRequest>(r#"{"step":{"id":"7","delivery":"8","name":"notify","result":null}}"#)?;
    let absent = decoded::<HandlerRequest>(r#"{"step":{"id":"7","delivery":"8","name":"notify"}}"#)?;
    assert_matches!(
        (null, absent),
        (HandlerRequest::Step { id: _, delivery: _, name: _, result: Some(result) }, HandlerRequest::Step { id: _, delivery: _, name: _, result: None }) if result.get() == "null",
        "a step recording `null`, then one looking its result up"
    );
    Ok(())
}

#[test]
fn published_schema_advertises_the_retry_contract_and_shutdown_default() -> Result<(), Failed> {
    let open = schemars::schema_for!(WorkerOptions);
    let stop = schemars::schema_for!(Shutdown);
    let retry = open.as_value().pointer("/properties/retry/default");
    let document = open.as_value();
    let dereference = |schema: &serde_json::Value| schema.get("$ref").and_then(serde_json::Value::as_str).and_then(|reference| document.pointer(reference.trim_start_matches('#')));
    let attempts = document.pointer("/properties/retry").and_then(dereference).and_then(|inputs| inputs.pointer("/properties/attempts")).and_then(dereference);
    assert_eq!(retry, Some(&serde_json::json!({"attempts":5,"cap":"PT5M","initial":"PT1S","jitter":false})), "SDKs can obtain the same retry defaults exposed by an omitted declaration");
    assert_eq!(
        (attempts.and_then(|schema| schema.get("minimum")).and_then(serde_json::Value::as_f64), attempts.and_then(|schema| schema.get("maximum")).and_then(serde_json::Value::as_f64),),
        (Some(1.0), Some(f64::from(i32::MAX - 1))),
        "the schema reserves one extra signed database attempt for exhaustion",
    );
    assert_eq!(stop.as_value().pointer("/properties/grace_period/default"), Some(&serde_json::json!("PT8S")), "the schema publishes the default shutdown grace");
    let limit = decoded::<WorkerOptions>(r#"{"source":{"queue":{"store":"memory"}},"retry":{"attempts":2147483646}}"#)?;
    assert_eq!(limit.retry.attempts.get(), (i32::MAX - 1).cast_unsigned(), "the decoder accepts the top of the advertised range");
    Ok(())
}

#[rstest]
#[case::answer_with_a_field_no_form_holds(r#"{"retry":{"after":"10s"}}"#, refused::<Outcome>, &["retry", "after"], "unknown field")]
#[case::answer_retrying_after_no_time(r#"{"retry":{"delay":"0s"}}"#, refused::<Outcome>, &["retry", "delay"], "is not above zero")]
#[case::send_naming_a_header_twice(r#"{"payload":{},"headers":{"traceparent":"a","traceparent":"b"}}"#, refused::<NewJob>, &["headers"], "duplicate key")]
#[case::send_with_a_field_no_send_holds(r#"{"payload":{},"after":"10s"}"#, refused::<NewJob>, &["after"], "unknown field")]
#[case::opening_with_a_cron_beside_its_source(r#"{"source":{"queue":{"store":"memory"}},"cron":"0 3 * * *"}"#, refused::<WorkerOptions>, &["cron"], "unknown field")]
#[case::opening_of_a_bare_store_link(r#"{"source":{"store":"memory"}}"#, refused::<WorkerOptions>, &["source"], "unknown variant")]
#[case::opening_of_a_store_no_queue_reads(r#"{"source":{"queue":{"store":"valkey"}}}"#, refused::<WorkerOptions>, &["source", "queue", "store"], "unknown variant")]
#[case::opening_of_a_schedule_with_an_empty_list_element(
    r#"{"source":{"schedule":{"cron":"0,,5 3 * * *","into":{"store":"memory"}}}}"#,
    refused::<WorkerOptions>,
    &["source", "schedule", "cron"], "cron expression `0,,5 3 * * *` is refused"
)]
#[case::opening_of_a_stream_without_its_worker(
    r#"{"source":{"stream":{"store":"postgres","url":"postgres://db/a","name":"a","app":"api"}}}"#,
    refused::<WorkerOptions>,
    &["source", "stream"], "missing field `worker`"
)]
#[case::opening_retrying_by_a_backoff(
    r#"{"source":{"queue":{"store":"memory"}},"retry":{"backoff":"exponential"}}"#,
    refused::<WorkerOptions>,
    &["retry", "backoff"],
    "unknown field",
)]
#[case::opening_of_no_attempts(r#"{"source":{"queue":{"store":"memory"}},"retry":{"attempts":0}}"#, refused::<WorkerOptions>, &["retry", "attempts"], "attempts lie outside")]
#[case::opening_of_attempts_past_the_most(
    r#"{"source":{"queue":{"store":"memory"}},"retry":{"attempts":2147483647}}"#,
    refused::<WorkerOptions>,
    &["retry", "attempts"],
    "attempts lie outside",
)]
#[case::opening_timed_out_after_no_time(r#"{"source":{"queue":{"store":"memory"}},"timeout":"0s"}"#, refused::<WorkerOptions>, &["timeout"], "is not above zero")]
#[case::opening_timed_out_below_zero(r#"{"source":{"queue":{"store":"memory"}},"timeout":"-1ns"}"#, refused::<WorkerOptions>, &["timeout"], "is not above zero")]
#[case::opening_timed_out_by_a_part_of_a_microsecond(
    r#"{"source":{"queue":{"store":"memory"}},"timeout":"1ns"}"#,
    refused::<WorkerOptions>,
    &["timeout"],
    "holds a part of a microsecond",
)]
#[case::opening_timed_out_in_months(r#"{"source":{"queue":{"store":"memory"}},"timeout":"1mo"}"#, refused::<WorkerOptions>, &["timeout"], "has no fixed length")]
#[case::opening_timed_out_with_no_unit(r#"{"source":{"queue":{"store":"memory"}},"timeout":"10"}"#, refused::<WorkerOptions>, &["timeout"], "duration")]
#[case::poll_of_slots_past_its_range(r#"{"slots":65536}"#, refused::<Poll>, &["slots"], "expected u16")]
#[case::stop_with_a_field_it_lacks(r#"{"grace_period":"30s","timeout":"1m"}"#, refused::<Shutdown>, &["timeout"], "unknown field")]
#[case::wait_stating_no_timeout(r#"{"wait":{"id":"7","delivery":"8","name":"approved"}}"#, refused::<HandlerRequest>, &["wait"], "missing field `timeout`")]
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
fn replies_answer_each_call_under_its_key() -> Result<(), Failed> {
    let replies = vec![
        HandlerResponse::Step { result: Some(decoded(r#"{"id":"ch_1"}"#)?) },
        HandlerResponse::Step { result: None },
        HandlerResponse::Step { result: Some(decoded("null")?) },
        HandlerResponse::Sleep(false),
        HandlerResponse::Wait(Some(SignalResult::Signal(decoded(r#"{"by":"ana"}"#)?))),
        HandlerResponse::Wait(Some(SignalResult::Timeout)),
        HandlerResponse::Wait(None),
        HandlerResponse::Signal(1),
        HandlerResponse::Key("054f0f7a-ddbd-c885-6ad0-180970057f4e".to_owned()),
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
          "signal": {"by":"ana"}
        }
      },
      {
        "wait": "timeout"
      },
      {
        "wait": null
      },
      {
        "signal": 1
      },
      {
        "key": "054f0f7a-ddbd-c885-6ad0-180970057f4e"
      }
    ]
    "#);
    assert_eq!(
        serde_json::to_string(&[Replay::Queued, Replay::Unavailable, Replay::KeyInUse])?,
        r#"["queued","unavailable","key_in_use"]"#,
        "replay distinguishes success, absence and an active deduplication key",
    );
    Ok(())
}
