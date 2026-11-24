//! Messages between the worker core and a binding, each one JSON value tagged as a value with forms is: a bare word for a form with no field, else one key holding its fields.

use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use rstest::rstest;
use serde::{Deserialize, Serialize};
use serde_json::error::Category;
use serde_json::{Deserializer, Number, Value};
use serde_path_to_error::{Path, Segment};
use zirbana_worker::{Envelope, Message, Outcome, Poll, Reason, Timestamp};

/// `message` decoded as `T`, a refusal naming the path of the field it refuses.
fn decoded<'message, T>(message: &'message str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'message> {
    serde_path_to_error::deserialize(&mut Deserializer::from_str(message))
}

/// The name of each step of `path`, a field or a form, or none where a step is an index or a key that is no text.
fn keys(path: &Path) -> Option<Vec<&str>> {
    path.iter()
        .map(|segment| match segment {
            Segment::Map { key } | Segment::Enum { variant: key } => Some(key.as_str()),
            Segment::Seq { index: _ } | Segment::Unknown => None,
        })
        .collect()
}

/// A JSON value that holds no list at any depth, each object of it a record or a map.
#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
enum Listless {
    Null(()),
    Flag(bool),
    Number(Number),
    Text(String),
    Object(BTreeMap<String, Self>),
}

/// The `traceparent` header the golden messages carry.
const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

#[rstest]
#[case::completed(include_str!("messages/completed.json"), Outcome::Completed)]
#[case::retry_after_a_delay(include_str!("messages/retry-after-a-delay.json"), Outcome::Retry { delay: Some(Duration::from_secs(10)) })]
#[case::retry_with_no_delay(include_str!("messages/retry-with-no-delay.json"), Outcome::Retry { delay: None })]
#[case::failed(include_str!("messages/failed.json"), Outcome::Failed)]
fn handler_answer_decodes_from_its_golden_message(#[case] message: &str, #[case] want: Outcome) -> Result<(), Box<dyn Error>> {
    assert_eq!(decoded::<Outcome>(message)?, want, "message: {message}");
    Ok(())
}

/// A payload is any JSON value, kept as the text its writer sent, since the core never reads it (decision 114).
#[rstest]
#[case::bare_golden(include_str!("messages/send-bare.json"), r#"{ "id": "<id>" }"#, None, None, &[])]
#[case::full_golden(include_str!("messages/send-full.json"), r#"{ "id": "<id>" }"#, Some("<id>"), Some(Duration::from_secs(10)), &[("traceparent", TRACEPARENT)])]
#[case::payload_of_null(r#"{"payload":null}"#, "null", None, None, &[])]
#[case::payload_of_text(r#"{"payload":"hello"}"#, r#""hello""#, None, None, &[])]
// 2^53 + 1 is past what a double holds exactly, and `1.00` reads as the number 1.
#[case::payload_of_numbers_a_double_would_change(r#"{"payload":[9007199254740993,1.00]}"#, "[9007199254740993,1.00]", None, None, &[])]
#[case::key_of_null(r#"{"payload":{},"key":null}"#, "{}", None, None, &[])]
#[case::key_of_no_text(r#"{"payload":{},"key":""}"#, "{}", Some(""), None, &[])]
#[case::headers_of_no_entry(r#"{"payload":{},"headers":{}}"#, "{}", None, None, &[])]
#[case::headers_out_of_order(r#"{"payload":{},"headers":{"b":"2","a":"1"}}"#, "{}", None, None, &[("a", "1"), ("b", "2")])]
fn send_decodes_into_its_payload_key_delay_and_headers(
    #[case] message: &str,
    #[case] payload: &str,
    #[case] key: Option<&str>,
    #[case] delay: Option<Duration>,
    #[case] headers: &[(&str, &str)],
) -> Result<(), Box<dyn Error>> {
    let got = decoded::<Message>(message)?;
    let want = (payload, key, delay, headers.iter().map(|&(name, text)| (name.to_owned(), text.to_owned())).collect());
    assert_eq!((got.payload.get(), got.key.as_deref(), got.delay, got.headers), want, "message: {message}");
    Ok(())
}

#[rstest]
#[case::iso_8601(r#""PT10S""#, Duration::from_secs(10))]
#[case::units_together(r#""1h 30m""#, Duration::from_mins(90))]
#[case::one_nanosecond(r#""1ns""#, Duration::from_nanos(1))]
#[case::days_of_24_hours(r#""2d""#, Duration::from_hours(48))]
#[case::weeks_of_seven_such_days(r#""1w""#, Duration::from_hours(168))]
#[case::null("null", _)]
fn delay_of_a_retry_or_a_send_reads_a_document_time_or_null(#[case] delay: &str, #[case(opt)] want: Option<Duration>) -> Result<(), Box<dyn Error>> {
    let retry = decoded::<Outcome>(&format!(r#"{{"retry":{{"delay":{delay}}}}}"#))?;
    let send = decoded::<Message>(&format!(r#"{{"payload":{{}},"delay":{delay}}}"#))?;
    assert_eq!((retry, send.delay), (Outcome::Retry { delay: want }, want), "delay: {delay}");
    Ok(())
}

/// A time is text jiff reads, above zero, and holds no month or year (decisions 102 and 119).
#[rstest]
#[case::zero(r#""0s""#)]
#[case::zero_in_iso_8601(r#""PT0S""#)]
#[case::a_nanosecond_below_zero(r#""-1ns""#)]
#[case::below_zero_in_iso_8601(r#""-PT10S""#)]
#[case::in_the_past(r#""10s ago""#)]
#[case::months(r#""1mo""#)]
#[case::months_in_iso_8601(r#""P1M""#)]
#[case::years(r#""1y""#)]
#[case::number("10")]
#[case::text_with_no_unit(r#""10""#)]
#[case::no_text(r#""""#)]
fn delay_of_a_retry_or_a_send_outside_a_time_above_zero_is_refused_at_its_field(#[case] delay: &str) {
    let retry = decoded::<Outcome>(&format!(r#"{{"retry":{{"delay":{delay}}}}}"#));
    let send = decoded::<Message>(&format!(r#"{{"payload":{{}},"delay":{delay}}}"#));
    assert_matches!(&retry, Err(error) if keys(error.path()) == Some(vec!["retry", "delay"]) && error.inner().classify() == Category::Data, "{delay}");
    assert_matches!(&send, Err(error) if keys(error.path()) == Some(vec!["delay"]) && error.inner().classify() == Category::Data, "{delay}");
}

#[rstest]
#[case::key_no_form_holds(r#"{"retry":{"after":"10s"}}"#, &["retry", "after"], Category::Data)]
#[case::word_no_form_holds(r#""done""#, &[], Category::Data)]
#[case::word_of_another_case(r#""COMPLETED""#, &[], Category::Data)]
#[case::bare_word_for_a_form_with_fields(r#""retry""#, &["retry"], Category::Data)]
#[case::object_for_a_form_with_no_field(r#"{"completed":{}}"#, &["completed"], Category::Data)]
#[case::text_for_the_fields_of_a_form(r#"{"retry":"10s"}"#, &["retry"], Category::Data)]
#[case::field_named_twice(r#"{"retry":{"delay":"10s","delay":"20s"}}"#, &["retry"], Category::Data)]
#[case::two_forms_in_one_object(r#"{"retry":{},"failed":{}}"#, &[], Category::Syntax)]
#[case::object_of_no_form("{}", &[], Category::Syntax)]
#[case::number_for_a_form("5", &[], Category::Syntax)]
fn handler_answer_outside_its_forms_is_refused_at_its_path(#[case] message: &str, #[case] path: &[&str], #[case] category: Category) {
    let got = decoded::<Outcome>(message);
    assert_matches!(&got, Err(error) if keys(error.path()).as_deref() == Some(path) && error.inner().classify() == category, "message: {message}");
}

#[rstest]
#[case::key_as_a_number(r#"{"payload":{},"key":5}"#, &["key"])]
#[case::field_no_send_holds(r#"{"payload":{},"after":"10s"}"#, &["after"])]
#[case::field_named_twice(r#"{"payload":{},"key":"a","key":"b"}"#, &[])]
#[case::headers_of_null(r#"{"payload":{},"headers":null}"#, &["headers"])]
#[case::header_as_a_number(r#"{"payload":{},"headers":{"traceparent":1}}"#, &["headers", "traceparent"])]
#[case::header_named_twice(r#"{"payload":{},"headers":{"traceparent":"a","traceparent":"b"}}"#, &["headers"])]
#[case::no_payload(r#"{"key":"<id>"}"#, &[])]
fn send_outside_its_form_is_refused_at_its_field(#[case] message: &str, #[case] path: &[&str]) {
    let got = decoded::<Message>(message);
    assert_matches!(&got, Err(error) if keys(error.path()).as_deref() == Some(path) && error.inner().classify() == Category::Data, "message: {message}");
}

#[test]
fn work_encodes_as_its_golden_message() -> Result<(), Box<dyn Error>> {
    let work = Poll::Work(Envelope {
        id: "9007199254740993".to_owned(),
        attempt: const { NonZero::new(2).unwrap() },
        enqueued: Timestamp::constant(1_795_489_200, 0),
        headers: BTreeMap::from([("traceparent".to_owned(), TRACEPARENT.to_owned())]),
        payload: decoded(r#"{"id":"<id>"}"#)?,
    });
    assert_eq!(serde_json::to_value(&work)?, decoded::<Value>(include_str!("messages/work.json"))?);
    Ok(())
}

/// An envelope writes its payload as the text it holds, every header map, an empty one too, and its enqueued instant to the nanosecond
/// (decisions 114 and 115).
#[test]
fn work_writes_its_payload_as_sent_beside_no_header_and_an_instant_to_the_nanosecond() -> Result<(), Box<dyn Error>> {
    let work = Poll::Work(Envelope {
        id: "1732406400000-0".to_owned(),
        attempt: NonZero::<u32>::MIN,
        enqueued: Timestamp::constant(1_795_489_200, 123_456_789),
        headers: BTreeMap::new(),
        payload: decoded("[9007199254740993,1.00]")?,
    });
    let want = r#"{"work":{"id":"1732406400000-0","attempt":1,"enqueued":"2026-11-24T03:00:00.123456789Z","headers":{},"payload":[9007199254740993,1.00]}}"#;
    assert_eq!(serde_json::to_string(&work)?, want);
    Ok(())
}

#[rstest]
#[case::cancel_by_shutdown(Poll::Cancel { id: "9007199254740993".to_owned(), reason: Reason::Shutdown }, include_str!("messages/cancel-by-shutdown.json"))]
#[case::cancel_by_timeout(Poll::Cancel { id: "1732406400000-0".to_owned(), reason: Reason::Timeout }, include_str!("messages/cancel-by-timeout.json"))]
#[case::shutdown(Poll::Shutdown, include_str!("messages/shutdown.json"))]
fn poll_result_encodes_as_its_golden_message(#[case] poll: Poll, #[case] message: &str) -> Result<(), Box<dyn Error>> {
    assert_eq!(serde_json::to_value(&poll)?, decoded::<Value>(message)?, "message: {message}");
    Ok(())
}

/// Each golden message holds every record as an object and no list, so the list serde's derive also reads as a record is a form no binding
/// writes (decision 442).
#[rstest]
fn golden_message_holds_each_record_as_an_object_and_no_list(
    #[files("tests/messages/*.json")]
    #[mode = str]
    message: &str,
) -> Result<(), Box<dyn Error>> {
    assert_eq!(serde_json::to_value(decoded::<Listless>(message)?)?, decoded::<Value>(message)?, "{message}");
    Ok(())
}
