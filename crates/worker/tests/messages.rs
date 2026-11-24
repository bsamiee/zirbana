//! Messages between the worker core and a binding, each one JSON value tagged as a value with forms is: a bare word for a form with no field, else one key holding its fields.

use core::assert_matches;
use core::error::Error;
use core::time::Duration;

use rstest::rstest;
use serde::Deserialize;
use serde_json::error::Category;
use serde_json::{Deserializer, Value};
use serde_path_to_error::Track;
use zirbana_worker::{Outcome, Poll, Reason};

/// `message` decoded as `T`, a refusal naming the path of the field it refuses, or the root for input after the message.
fn decoded<'message, T>(message: &'message str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'message> {
    let (mut json, mut track) = (Deserializer::from_str(message), Track::new());
    T::deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track)).and_then(|value| json.end().map(|()| value)).map_err(|source| serde_path_to_error::Error::new(track.path(), source))
}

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
#[case::iso_8601(r#""PT10S""#, Some(Duration::from_secs(10)))]
#[case::one_nanosecond(r#""1ns""#, Some(Duration::from_nanos(1)))]
#[case::days_of_24_hours(r#""2d""#, Some(Duration::from_hours(48)))]
#[case::null("null", None)]
fn retry_delay_reads_a_document_time_or_null(#[case] delay: &str, #[case] want: Option<Duration>) -> Result<(), Box<dyn Error>> {
    assert_eq!(decoded::<Outcome>(&format!(r#"{{"retry":{{"delay":{delay}}}}}"#))?, Outcome::Retry { delay: want }, "delay: {delay}");
    Ok(())
}

#[rstest]
#[case::zero("0s", "not above zero")]
#[case::a_nanosecond_below_zero("-1ns", "not above zero")]
#[case::months("1mo", "no fixed length")]
fn retry_delay_not_above_zero_or_of_no_fixed_length_is_refused_at_its_field_with_its_reason(#[case] text: &str, #[case] reason: &str) {
    let got = decoded::<Outcome>(&format!(r#"{{"retry":{{"delay":"{text}"}}}}"#));
    assert_matches!(&got, Err(error) if error.path().to_string() == "retry.delay" && error.inner().classify() == Category::Data && error.inner().to_string().contains(reason), "delay: {text}");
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
#[case::cancel_by_shutdown(Poll::Cancel { id: "9007199254740993".to_owned(), reason: Reason::Shutdown }, include_str!("messages/cancel-by-shutdown.json"))]
#[case::cancel_by_timeout(Poll::Cancel { id: "1732406400000-0".to_owned(), reason: Reason::Timeout }, include_str!("messages/cancel-by-timeout.json"))]
#[case::shutdown(Poll::Shutdown, include_str!("messages/shutdown.json"))]
fn poll_result_encodes_as_its_golden_message(#[case] poll: Poll, #[case] message: &str) -> Result<(), Box<dyn Error>> {
    assert_eq!(serde_json::to_value(&poll)?, decoded::<Value>(message)?, "message: {message}");
    Ok(())
}
