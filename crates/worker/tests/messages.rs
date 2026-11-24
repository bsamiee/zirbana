//! Messages between the worker core and a binding, each one JSON value tagged as a value with forms is: a bare word for a form with no field, else one key holding its fields.

use core::error::Error;
use core::time::Duration;

use rstest::rstest;
use serde::Deserialize;
use serde_json::error::Category;
use serde_json::{Deserializer, Value};
use zirbana_worker::{Outcome, Poll, Reason};

/// `message` decoded as `T`, a refusal naming the path of the field it refuses.
fn decoded<'message, T>(message: &'message str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'message> {
    serde_path_to_error::deserialize(&mut Deserializer::from_str(message))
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
#[case::seconds("90s", Duration::from_secs(90))]
#[case::units_together("1h 30m", Duration::from_mins(90))]
#[case::iso_8601("PT10S", Duration::from_secs(10))]
#[case::fraction_of_a_second("1.5s", Duration::from_millis(1_500))]
#[case::one_nanosecond("1ns", Duration::from_nanos(1))]
#[case::days_of_24_hours("2d", Duration::from_hours(48))]
#[case::weeks_of_7_days("1w 1d", Duration::from_hours(192))]
fn retry_delay_reads_as_jiff_reads_a_document_time(#[case] text: &str, #[case] want: Duration) -> Result<(), Box<dyn Error>> {
    assert_eq!(decoded::<Outcome>(&format!(r#"{{"retry":{{"delay":"{text}"}}}}"#))?, Outcome::Retry { delay: Some(want) }, "delay: {text}");
    Ok(())
}

#[rstest]
#[case::zero("0s", "is not above zero")]
#[case::negative("-10s", "is not above zero")]
#[case::in_the_past("10s ago", "is not above zero")]
#[case::months("1mo", "is no length of time")]
#[case::years("1y", "is no length of time")]
#[case::number_without_unit("10", "is no length of time")]
#[case::empty("", "is no length of time")]
fn retry_delay_not_above_zero_or_of_no_fixed_length_is_refused_at_its_field_with_its_text(#[case] text: &str, #[case] refusal: &str) {
    let got = decoded::<Outcome>(&format!(r#"{{"retry":{{"delay":"{text}"}}}}"#));
    assert!(
        matches!(&got, Err(error) if error.path().to_string() == "retry.delay" && error.inner().classify() == Category::Data && error.inner().to_string().starts_with(&format!("retry delay `{text}` {refusal}"))),
        "delay: {text}: {got:?}"
    );
}

#[rstest]
#[case::key_no_form_holds(r#"{"retry":{"after":"10s"}}"#, "unknown field `after`")]
#[case::word_no_form_holds(r#""done""#, "unknown variant `done`")]
fn handler_answer_outside_its_forms_is_refused(#[case] message: &str, #[case] refusal: &str) {
    let got = decoded::<Outcome>(message);
    assert!(matches!(&got, Err(error) if error.inner().classify() == Category::Data && error.inner().to_string().starts_with(refusal)), "message: {message}: {got:?}");
}

#[rstest]
#[case::cancel_by_shutdown(Poll::Cancel { id: "9007199254740993", reason: Reason::Shutdown }, include_str!("messages/cancel-by-shutdown.json"))]
#[case::cancel_by_timeout(Poll::Cancel { id: "1732406400000-0", reason: Reason::Timeout }, include_str!("messages/cancel-by-timeout.json"))]
#[case::shutdown(Poll::Shutdown, include_str!("messages/shutdown.json"))]
fn poll_result_encodes_as_its_golden_message(#[case] poll: Poll<&str>, #[case] message: &str) -> Result<(), Box<dyn Error>> {
    assert_eq!(serde_json::to_value(&poll)?, decoded::<Value>(message)?, "message: {message}");
    Ok(())
}
