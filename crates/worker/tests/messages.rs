//! Messages between the worker core and a binding, each one JSON value tagged as a value with forms is: a bare word for a form with no field, else one key holding its fields.

use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use rstest::rstest;
use serde::Deserialize;
use serde_json::error::Category;
use serde_json::{Deserializer, Value, json};
use serde_path_to_error::Track;
use zirbana_worker::{Envelope, Message, Outcome, Poll, Reason, Timestamp};

/// `message` decoded as `T`, a refusal naming the path of the field it refuses, or the root for input after the message.
fn decoded<'message, T>(message: &'message str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'message> {
    let (mut json, mut track) = (Deserializer::from_str(message), Track::new());
    T::deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track)).and_then(|value| json.end().map(|()| value)).map_err(|source| serde_path_to_error::Error::new(track.path(), source))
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

#[rstest]
#[case::bare(include_str!("messages/send-bare.json"), None, None, &[])]
#[case::full(include_str!("messages/send-full.json"), Some("<id>"), Some(Duration::from_secs(10)), &[("traceparent", TRACEPARENT)])]
fn send_decodes_from_its_golden_message(#[case] message: &str, #[case] key: Option<&str>, #[case] delay: Option<Duration>, #[case] headers: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let got = decoded::<Message>(message)?;
    let want = (json!({ "id": "<id>" }), key, delay, headers.iter().map(|&(name, text)| (name.to_owned(), text.to_owned())).collect());
    assert_eq!((serde_json::to_value(&got.payload)?, got.key.as_deref(), got.delay, got.headers), want, "message: {message}");
    Ok(())
}

#[rstest]
#[case::iso_8601(r#""PT10S""#, Some(Duration::from_secs(10)))]
#[case::units_together(r#""1h 30m""#, Some(Duration::from_mins(90)))]
#[case::one_nanosecond(r#""1ns""#, Some(Duration::from_nanos(1)))]
#[case::days_of_24_hours(r#""2d""#, Some(Duration::from_hours(48)))]
#[case::null("null", None)]
fn delay_of_a_retry_or_a_send_reads_a_document_time_or_null(#[case] delay: &str, #[case] want: Option<Duration>) -> Result<(), Box<dyn Error>> {
    let retry = decoded::<Outcome>(&format!(r#"{{"retry":{{"delay":{delay}}}}}"#))?;
    let send = decoded::<Message>(&format!(r#"{{"payload":{{}},"delay":{delay}}}"#))?;
    assert_eq!((retry, send.delay), (Outcome::Retry { delay: want }, want), "delay: {delay}");
    Ok(())
}

#[rstest]
#[case::zero("0s", "not above zero")]
#[case::a_nanosecond_below_zero("-1ns", "not above zero")]
#[case::in_the_past("10s ago", "not above zero")]
#[case::months("1mo", "no fixed length")]
fn delay_of_a_retry_or_a_send_not_above_zero_or_of_no_fixed_length_is_refused_at_its_field_with_its_reason(#[case] text: &str, #[case] reason: &str) {
    let retry = decoded::<Outcome>(&format!(r#"{{"retry":{{"delay":"{text}"}}}}"#)).err();
    let send = decoded::<Message>(&format!(r#"{{"payload":{{}},"delay":"{text}"}}"#)).err();
    for (got, path) in [(retry, "retry.delay"), (send, "delay")] {
        assert_matches!(&got, Some(error) if error.path().to_string() == path && error.inner().classify() == Category::Data && error.inner().to_string().contains(reason), "{path}: {text}");
    }
}

#[rstest]
#[case::key_no_form_holds(r#"{"retry":{"after":"10s"}}"#, "retry.after", Category::Data)]
#[case::word_no_form_holds(r#""done""#, ".", Category::Data)]
#[case::word_of_another_case(r#""COMPLETED""#, ".", Category::Data)]
#[case::bare_word_for_a_form_with_fields(r#""retry""#, "retry", Category::Data)]
#[case::object_for_a_form_with_no_field(r#"{"completed":{}}"#, "completed", Category::Data)]
#[case::two_forms_in_one_object(r#"{"retry":{},"failed":{}}"#, ".", Category::Syntax)]
#[case::object_of_no_form("{}", ".", Category::Syntax)]
#[case::delay_as_a_number(r#"{"retry":{"delay":10}}"#, "retry.delay", Category::Data)]
#[case::delay_with_no_unit(r#"{"retry":{"delay":"10"}}"#, "retry.delay", Category::Data)]
#[case::delay_of_no_text(r#"{"retry":{"delay":""}}"#, "retry.delay", Category::Data)]
fn handler_answer_outside_its_forms_is_refused_at_its_path(#[case] message: &str, #[case] path: &str, #[case] category: Category) {
    let got = decoded::<Outcome>(message);
    assert_matches!(&got, Err(error) if error.path().to_string() == path && error.inner().classify() == category, "message: {message}");
}

#[rstest]
#[case::delay_with_no_unit(r#"{"payload":{},"delay":"10"}"#, "delay")]
#[case::delay_as_a_number(r#"{"payload":{},"delay":10}"#, "delay")]
#[case::key_as_a_number(r#"{"payload":{},"key":5}"#, "key")]
#[case::field_no_send_holds(r#"{"payload":{},"after":"10s"}"#, "after")]
#[case::header_as_a_number(r#"{"payload":{},"headers":{"traceparent":1}}"#, "headers.traceparent")]
#[case::header_named_twice(r#"{"payload":{},"headers":{"traceparent":"a","traceparent":"b"}}"#, "headers")]
#[case::no_payload(r#"{"key":"<id>"}"#, ".")]
fn send_outside_its_form_is_refused_at_its_field(#[case] message: &str, #[case] path: &str) {
    let got = decoded::<Message>(message);
    assert_matches!(&got, Err(error) if error.path().to_string() == path && error.inner().classify() == Category::Data, "message: {message}");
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

#[rstest]
#[case::cancel_by_shutdown(Poll::Cancel { id: "9007199254740993".to_owned(), reason: Reason::Shutdown }, include_str!("messages/cancel-by-shutdown.json"))]
#[case::cancel_by_timeout(Poll::Cancel { id: "1732406400000-0".to_owned(), reason: Reason::Timeout }, include_str!("messages/cancel-by-timeout.json"))]
#[case::shutdown(Poll::Shutdown, include_str!("messages/shutdown.json"))]
fn poll_result_encodes_as_its_golden_message(#[case] poll: Poll, #[case] message: &str) -> Result<(), Box<dyn Error>> {
    assert_eq!(serde_json::to_value(&poll)?, decoded::<Value>(message)?, "message: {message}");
    Ok(())
}
