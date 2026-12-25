use core::time::Duration;

use proptest::prelude::{any, prop_assert_eq, prop_oneof};
use proptest::property_test;
use rstest::rstest;
use zirbana_jobs::PositiveDuration;
use zirbana_jobs::bindings::WorkerOptions;

// --- [FIXTURES] ------------------------------------------------------------------------

const LONGEST: u64 = 1_000 * 365 * 24 * 60 * 60 * 1_000_000;

fn decoded<'text, T: serde::Deserialize<'text>>(text: &'text str) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_length_holds_whole_microseconds_up_to_what_a_store_counts(
    #[strategy = prop_oneof![0_u64..3_000, (LONGEST - 2)..(LONGEST + 3), 0..LONGEST, any::<u64>()]] micros: u64,
    #[strategy = prop_oneof![0_u64..1, 0_u64..1_000]] nanos: u64,
) {
    let length = Duration::from_micros(micros) + Duration::from_nanos(nanos);
    let held = PositiveDuration::new(length);
    prop_assert_eq!(held.map(PositiveDuration::get), (nanos == 0 && (1..=LONGEST).contains(&micros)).then_some(length));
    if let Some(held) = held {
        prop_assert_eq!(decoded::<PositiveDuration>(&serde_json::to_string(&held)?)?, held, "read back from its text");
    }
}

#[rstest]
#[case::iso_8601("PT10S", 10)]
#[case::units_together("1h 30m", 5_400)]
#[case::days_of_24_hours("2d", 172_800)]
fn a_length_reads_the_grammar_of_the_definition(#[case] text: &str, #[case] seconds: u64) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    assert_eq!(decoded::<PositiveDuration>(&format!("{text:?}"))?.get(), Duration::from_secs(seconds));
    Ok(())
}

#[rstest]
#[case::misspelt(r#""worker":{"retry":{"backoff":"8s"}}"#, "worker.retry.backoff")]
#[case::without_attempts(r#""worker":{"retry":{"attempts":0}}"#, "worker.retry.attempts")]
#[case::without_slots(r#""slots":0"#, "slots")]
#[case::without_time(r#""worker":{"timeout":"0s"}"#, "worker.timeout")]
#[case::of_no_fixed_length(r#""worker":{"timeout":"1mo"}"#, "worker.timeout")]
#[case::beyond_a_calendar(r#""worker":{"timeout":"366001d"}"#, "worker.timeout")]
#[case::on_no_schedule(r#""worker":{"schedules":[{"cron":"0,,5 3 * * *"}]}"#, "worker.schedules[0].cron")]
fn a_setting_the_worker_cannot_keep_is_refused_at_its_field(#[case] setting: &str, #[case] field: &str) {
    let refused = decoded::<WorkerOptions>(&format!(r#"{{"protocol":"any","source":{{"url":"postgres://db/media","name":"uploads"}},{setting}}}"#));
    assert_eq!(refused.err().map(|error| error.path().to_string()).as_deref(), Some(field), "{setting}");
}
