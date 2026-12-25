use core::assert_matches;

use jiff::Timestamp;
use jiff::tz::{Offset, TimeZone};
use proptest::prelude::{Strategy, prop_assert, prop_assert_eq};
use proptest::property_test;
use proptest::sample::{select, subsequence};
use rstest::rstest;
use zirbana_jobs::{Cron, DstRule, MemoryQueue, MissedTimes, PositiveDuration, ScheduleError};
use zirbana_jobs_tests::Failed;
use zirbana_jobs_tests::schedules::replicas_send_missed_times_once;

// --- [FIXTURES] ------------------------------------------------------------------------

const EASTERN: &str = "EST5EDT,M3.2.0/2,M11.1.0/2";

fn schedules() -> impl Strategy<Value = Cron> {
    let listed = |values: Vec<u8>, most| subsequence(values, 1..=most).prop_map(|kept| kept.iter().map(u8::to_string).collect::<Vec<_>>().join(","));
    let zones = select(vec![TimeZone::UTC, TimeZone::fixed(Offset::constant(-5)), TimeZone::posix(EASTERN).unwrap_or(TimeZone::UTC)]);
    let rules = select(vec![DstRule::SingleValue, DstRule::NoWildcard, DstRule::All]);
    (listed((0..60).collect(), 4), listed((0..24).collect(), 4), select(vec!["*", "1", "15,29"]), select(vec!["*", "MON", "1-5"]), zones, rules)
        .prop_filter_map("a schedule the product accepts", |(minutes, hours, days, weekdays, zone, rule)| Cron::new(&format!("{minutes} {hours} {days} * {weekdays}"), zone, rule).ok())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn the_newest_time_includes_its_instant_and_nothing_lies_between_it_and_the_following(#[strategy = schedules()] cron: Cron, #[strategy = 0_i64..4_000_000_000] second: i64) {
    let at = Timestamp::constant(second, 1);
    let (newest, following) = (cron.newest(at), cron.following(at));
    prop_assert!(newest < Some(at) && Some(at) < following, "{:?} and {:?} around {} for {}", newest, following, at, cron);
    prop_assert_eq!(newest.map(|slot| (cron.newest(slot), cron.following(slot))), Some((newest, following)), "from the slot itself, for {}", cron);
    prop_assert_eq!(cron.to_string().parse::<Cron>().ok(), Some(cron), "read back from its text");
}

#[rstest]
#[case::skipped_by_the_spring_gap("30 2 * * *", "", "2026-03-07T07:31:00Z", "2026-03-08T07:00:00Z", "2026-03-09T06:30:00Z")]
#[case::repeated_by_the_autumn_fold("30 1 * * *", "", "2026-10-31T05:31:00Z", "2026-11-01T05:30:00Z", "2026-11-02T06:30:00Z")]
#[case::interval_over_the_spring_gap("*/30 * * * *", "", "2026-03-08T06:29:00Z", "2026-03-08T06:30:00Z", "2026-03-08T07:00:00Z")]
#[case::interval_over_the_autumn_fold("*/30 * * * *", "", "2026-11-01T05:15:00Z", "2026-11-01T05:30:00Z", "2026-11-01T06:00:00Z")]
#[case::list_as_an_interval("0 1,13 * * *", "single-value", "2026-11-01T05:00:00Z", "2026-11-01T06:00:00Z", "2026-11-01T18:00:00Z")]
#[case::list_as_fixed_times("0 1,13 * * *", "no-wildcard", "2026-11-01T05:00:00Z", "2026-11-01T18:00:00Z", "2026-11-02T06:00:00Z")]
#[case::step_as_an_interval("*/30 1 * * *", "no-wildcard", "2026-11-01T05:30:00Z", "2026-11-01T06:00:00Z", "2026-11-01T06:30:00Z")]
#[case::step_as_fixed_times("*/30 1 * * *", "all", "2026-11-01T05:30:00Z", "2026-11-02T06:00:00Z", "2026-11-02T06:30:00Z")]
fn a_fixed_time_runs_once_a_day_and_an_interval_keeps_running_where_clocks_change(
    #[case] expression: &str,
    #[case] rule: &str,
    #[case] after: Timestamp,
    #[case] first: Timestamp,
    #[case] second: Timestamp,
) -> Result<(), Failed> {
    let cron = format!("{expression} [{EASTERN}] {rule}").parse::<Cron>()?;
    assert_eq!([after, first].map(|at| cron.following(at)), [first, second].map(Some), "{cron}");
    Ok(())
}

#[rstest]
#[case::with_seconds("0 0 3 * * *")]
#[case::with_a_year("0 3 * * * 2030")]
#[case::on_no_day("0 0 31 4 *")]
#[case::with_an_empty_element("0,,5 3 * * *")]
fn an_expression_that_names_no_schedule_is_refused_with_its_text(#[case] expression: &str) {
    assert_matches!(expression.parse::<Cron>(), Err(ScheduleError::Expression { expression: refused, .. }) if refused == expression);
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn replicas_in_memory_send_missed_times_once(#[values(MissedTimes::All, MissedTimes::Newest, MissedTimes::Skip)] missed: MissedTimes) -> Result<(), Failed> {
    replicas_send_missed_times_once(&MemoryQueue::new(PositiveDuration::week()), missed).await
}
