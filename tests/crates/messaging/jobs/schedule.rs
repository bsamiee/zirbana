use core::{assert_matches, time::Duration};

use jiff::tz::{Offset, TimeZone};
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::{Just, Strategy, prop_assert, prop_assert_eq, prop_oneof};
use proptest::property_test;
use proptest::sample::{select, subsequence};
use rstest::rstest;
use zirbana_jobs::{Cron, DstRule, MissedTimes, PositiveDuration, ScheduleError};
use zirbana_jobs_tests::Failed;

use crate::decode;

// --- [FIXTURES] ------------------------------------------------------------------------

const EASTERN: &str = "EST5EDT,M3.2.0/2,M11.1.0/2";

fn eastern() -> TimeZone { TimeZone::posix(EASTERN).unwrap_or(TimeZone::UTC) }

fn instants() -> impl Strategy<Value = Timestamp> {
    let any_second = || (0_i64..4_000_000_000).prop_map(|second| Timestamp::constant(second, 1));
    let around_a_change =
        (any_second(), -7_200_i64..7_200).prop_filter_map("change of the clocks", |(at, seconds)| Some(eastern().following(at).next()?.timestamp() + SignedDuration::new(seconds, 1)));
    prop_oneof![any_second(), around_a_change]
}

fn cron_expressions() -> impl Strategy<Value = Cron> {
    let listed =
        |end| prop_oneof![3 => subsequence((0_u8..end).collect::<Vec<_>>(), 1..=4).prop_map(|values| values.iter().map(u8::to_string).collect::<Vec<_>>().join(",")), 1 => Just("*".to_owned())];
    let zones = select(vec![TimeZone::UTC, TimeZone::fixed(Offset::constant(-5)), eastern(), eastern()]);
    let rules = select(vec![DstRule::SingleValue, DstRule::NoWildcard, DstRule::All]);
    (listed(60), listed(24), select(vec!["*", "1", "15,29"]), select(vec!["*", "MON", "1-5"]), zones, rules)
        .prop_filter_map("valid cron expression", |(minutes, hours, days, weekdays, zone, rule)| Cron::new(&format!("{minutes} {hours} {days} * {weekdays}"), zone, rule).ok())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CRON]

#[property_test]
fn newest_and_following_are_adjacent_cron_occurrences(#[strategy = cron_expressions()] cron: Cron, #[strategy = instants()] at: Timestamp) {
    let (newest, following) = (cron.newest(at), cron.following(at));
    prop_assert!(newest < Some(at) && Some(at) < following, "{:?} and {:?} around {} for {}", newest, following, at, cron);
    prop_assert_eq!(newest.map(|slot| (cron.newest(slot), cron.following(slot))), Some((newest, following)), "from the slot itself, for {}", cron);
    prop_assert_eq!(following.and_then(|slot| cron.preceding(slot)), newest, "before the following slot, for {}", cron);
    prop_assert_eq!(cron.to_string().parse::<Cron>().ok(), Some(cron), "cron round trip");
}

#[rstest]
#[case::skipped_by_the_spring_gap("30 2 * * *", "", "2026-03-07T07:31:00Z", "2026-03-08T07:00:00Z", "2026-03-09T06:30:00Z")]
#[case::repeated_by_the_autumn_fold("30 1 * * *", "", "2026-10-31T05:31:00Z", "2026-11-01T05:30:00Z", "2026-11-02T06:30:00Z")]
#[case::interval_over_the_spring_gap("*/30 * * * *", "", "2026-03-08T06:29:00Z", "2026-03-08T06:30:00Z", "2026-03-08T07:00:00Z")]
#[case::interval_over_the_autumn_fold("*/30 * * * *", "", "2026-11-01T05:15:00Z", "2026-11-01T05:30:00Z", "2026-11-01T06:00:00Z")]
#[case::list_in_both_passes_of_the_fold("0,30 1 * * *", "", "2026-11-01T05:31:00Z", "2026-11-01T06:00:00Z", "2026-11-01T06:30:00Z")]
#[case::list_treated_as_fixed("0,30 1 * * *", "no-wildcard", "2026-11-01T05:31:00Z", "2026-11-02T06:00:00Z", "2026-11-02T06:30:00Z")]
#[case::interval_treated_as_fixed("*/30 * * * *", "all", "2026-11-01T05:31:00Z", "2026-11-01T07:00:00Z", "2026-11-01T07:30:00Z")]
fn daylight_saving_transitions(#[case] expression: &str, #[case] rule: &str, #[case] after: Timestamp, #[case] first: Timestamp, #[case] second: Timestamp) -> Result<(), Failed> {
    let cron = format!("{expression} [{EASTERN}] {rule}").parse::<Cron>()?;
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

#[test]
fn an_unknown_zone_or_rule_is_named() {
    assert_matches!("0 3 * * * [Europe/Atlantis]".parse::<Cron>(), Err(ScheduleError::TimeZone { name, .. }) if name == "Europe/Atlantis");
    assert_matches!("0 3 * * * [UTC] twice".parse::<Cron>(), Err(ScheduleError::DaylightSaving(rule)) if rule == "twice");
}

#[rstest]
#[case::every_time_after_the_last_one(MissedTimes::All, Some(1), 3, &[2, 3, 4])]
#[case::every_time_since_the_caller_began(MissedTimes::All, None, 3, &[3, 4])]
#[case::the_newest_alone(MissedTimes::Newest, Some(1), 3, &[4])]
#[case::a_newest_time_already_handled(MissedTimes::Newest, Some(4), 3, &[])]
#[case::a_time_after_the_caller_began(MissedTimes::Skip, Some(1), 3, &[4])]
#[case::a_time_before_the_caller_began(MissedTimes::Skip, None, 4, &[])]
#[case::a_time_handled_since_the_caller_began(MissedTimes::Skip, Some(4), 3, &[])]
fn due_times_follow_the_policy_for_missed_ones(#[case] missed: MissedTimes, #[case] last: Option<i64>, #[case] since: i64, #[case] expected: &[i64]) -> Result<(), Failed> {
    let (cron, half) = ("0 * * * *".parse::<Cron>()?, SignedDuration::from_mins(30));
    let hour = |count: i64| Timestamp::constant(count * 3_600, 0);
    let due = cron.due(missed, last.map(hour), hour(since) + half, hour(4) + half).collect::<Vec<_>>();
    assert_eq!(due, expected.iter().copied().map(hour).collect::<Vec<_>>(), "{missed:?} at half past four, with {last:?} handled and a caller that began at half past {since}");
    Ok(())
}

// --- [DURATIONS]

#[rstest]
#[case::none_at_all(Duration::ZERO, false)]
#[case::a_nanosecond(Duration::from_nanos(1), false)]
#[case::a_microsecond(Duration::from_micros(1), true)]
#[case::a_nanosecond_beyond_a_microsecond(Duration::from_nanos(1_001), false)]
#[case::a_thousand_years(Duration::from_hours(365_000 * 24), true)]
#[case::a_microsecond_beyond_a_thousand_years(Duration::from_hours(365_000 * 24) + Duration::from_micros(1), false)]
fn durations_are_whole_microseconds_up_to_a_thousand_years(#[case] length: Duration, #[case] is_stored: bool) {
    assert_eq!(PositiveDuration::new(length).map(PositiveDuration::get), is_stored.then_some(length));
}

#[property_test]
fn durations_survive_their_text(#[strategy = 1_u64..=1_000_000_000_000] micros: u64) {
    let length = PositiveDuration::new(Duration::from_micros(micros));
    prop_assert_eq!(length.map(|length| serde_json::to_string(&length)).transpose()?.map(|text| decode::<PositiveDuration>(&text)).transpose()?, length);
}

#[rstest]
#[case::iso_8601("PT10S", 10)]
#[case::units_together("1h 30m", 5_400)]
#[case::days_of_24_hours("2d", 172_800)]
fn durations_accept_definition_syntax(#[case] text: &str, #[case] seconds: u64) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    assert_eq!(decode::<PositiveDuration>(&format!(r#""{text}""#))?.get(), Duration::from_secs(seconds));
    Ok(())
}
