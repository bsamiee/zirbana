use core::{assert_matches, time::Duration};

use jiff::Timestamp;
use jiff::tz::{Offset, TimeZone};
use proptest::prelude::{Strategy, any, prop_assert, prop_assert_eq, prop_oneof};
use proptest::property_test;
use proptest::sample::{select, subsequence};
use rstest::rstest;
use zirbana_jobs::{Cron, DstRule, PositiveDuration, ScheduleError};
use zirbana_jobs_tests::Failed;

use crate::decode;

// --- [FIXTURES] ------------------------------------------------------------------------

const MAX_MICROS: u64 = 1_000 * 365 * 24 * 60 * 60 * 1_000_000;
const EASTERN: &str = "EST5EDT,M3.2.0/2,M11.1.0/2";

fn cron_expressions() -> impl Strategy<Value = Cron> {
    let listed = |end| subsequence((0_u8..end).collect::<Vec<_>>(), 1..=4).prop_map(|values| values.iter().map(u8::to_string).collect::<Vec<_>>().join(","));
    let zones = select(vec![TimeZone::UTC, TimeZone::fixed(Offset::constant(-5)), TimeZone::posix(EASTERN).unwrap_or(TimeZone::UTC)]);
    let rules = select(vec![DstRule::SingleValue, DstRule::NoWildcard, DstRule::All]);
    (listed(60), listed(24), select(vec!["*", "1", "15,29"]), select(vec!["*", "MON", "1-5"]), zones, rules)
        .prop_filter_map("valid cron expression", |(minutes, hours, days, weekdays, zone, rule)| Cron::new(&format!("{minutes} {hours} {days} * {weekdays}"), zone, rule).ok())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CRON]

#[property_test]
fn newest_and_following_are_adjacent_cron_occurrences(#[strategy = cron_expressions()] cron: Cron, #[strategy = 0_i64..4_000_000_000] second: i64) {
    let at = Timestamp::constant(second, 1);
    let (newest, following) = (cron.newest(at), cron.following(at));
    prop_assert!(newest < Some(at) && Some(at) < following, "{:?} and {:?} around {} for {}", newest, following, at, cron);
    prop_assert_eq!(newest.map(|slot| (cron.newest(slot), cron.following(slot))), Some((newest, following)), "from the slot itself, for {}", cron);
    prop_assert_eq!(cron.to_string().parse::<Cron>().ok(), Some(cron), "cron round trip");
}

#[rstest]
#[case::skipped_by_the_spring_gap("30 2 * * *", "2026-03-07T07:31:00Z", "2026-03-08T07:00:00Z", "2026-03-09T06:30:00Z")]
#[case::repeated_by_the_autumn_fold("30 1 * * *", "2026-10-31T05:31:00Z", "2026-11-01T05:30:00Z", "2026-11-02T06:30:00Z")]
#[case::interval_over_the_spring_gap("*/30 * * * *", "2026-03-08T06:29:00Z", "2026-03-08T06:30:00Z", "2026-03-08T07:00:00Z")]
#[case::interval_over_the_autumn_fold("*/30 * * * *", "2026-11-01T05:15:00Z", "2026-11-01T05:30:00Z", "2026-11-01T06:00:00Z")]
fn daylight_saving_transitions(#[case] expression: &str, #[case] after: Timestamp, #[case] first: Timestamp, #[case] second: Timestamp) -> Result<(), Failed> {
    let cron = format!("{expression} [{EASTERN}]").parse::<Cron>()?;
    assert_eq!([after, first].map(|at| cron.following(at)), [first, second].map(Some), "{cron}");
    Ok(())
}

#[rstest]
#[case::with_seconds("0 0 3 * * *")]
#[case::with_a_year("0 3 * * * 2030")]
#[case::on_no_day("0 0 31 4 *")]
#[case::with_an_empty_element("0,,5 3 * * *")]
fn invalid_cron_reports_the_expression(#[case] expression: &str) {
    assert_matches!(expression.parse::<Cron>(), Err(ScheduleError::Expression { expression: refused, .. }) if refused == expression);
}

// --- [DURATIONS]

#[property_test]
fn durations_require_positive_whole_microseconds_within_the_store_limit(
    #[strategy = prop_oneof![0_u64..3_000, (MAX_MICROS - 2)..(MAX_MICROS + 3), 0..MAX_MICROS, any::<u64>()]] micros: u64,
    #[strategy = prop_oneof![0_u64..1, 0_u64..1_000]] nanos: u64,
) {
    let duration = Duration::from_micros(micros) + Duration::from_nanos(nanos);
    let parsed = PositiveDuration::new(duration);
    prop_assert_eq!(parsed.map(PositiveDuration::get), (nanos == 0 && (1..=MAX_MICROS).contains(&micros)).then_some(duration));
    if let Some(value) = parsed {
        prop_assert_eq!(decode::<PositiveDuration>(&serde_json::to_string(&value)?)?, value, "JSON round trip");
    }
}

#[rstest]
#[case::iso_8601("PT10S", 10)]
#[case::units_together("1h 30m", 5_400)]
#[case::days_of_24_hours("2d", 172_800)]
fn durations_accept_definition_syntax(#[case] text: &str, #[case] seconds: u64) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    assert_eq!(decode::<PositiveDuration>(&format!(r#""{text}""#))?.get(), Duration::from_secs(seconds));
    Ok(())
}
