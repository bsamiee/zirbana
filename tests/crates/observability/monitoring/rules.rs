use core::{assert_matches, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use proptest::collection::btree_map;
use proptest::sample::select;
use proptest::{prop_assert_eq, property_test};
use rstest::rstest;
use zirbana_monitoring::InvalidSetting;
use zirbana_monitoring::alerts::{AlertState, Coverage, Evaluation, Rule, Severity};
use zirbana_monitoring::schedules::{Capture, CaptureSchedule};
use zirbana_monitoring::thresholds::{Limit, MetricRule, Reading, Side, Threshold, ThresholdState};
use zirbana_telemetry::metrics::{Instrument, metrics};
use zirbana_telemetry::{Batch, ServiceIdentity, TelemetryStore};

use crate::{Failure, Monitor, Site, Transport, WEB, at, decided};

// --- [VALUES] --------------------------------------------------------------------------

const MINUTE: Duration = Duration::from_mins(1);

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn judged(monitor: &Monitor<'_>, metric: &MetricRule, second: i64) -> Result<Evaluation<ThresholdState>, Failure> {
    let (evaluation, failures) = monitor.store.evaluate_metrics(WEB, slice::from_ref(metric), &monitor.site.telemetry, BTreeSet::new(), at(second)).await?;
    monitor.store.observe(&evaluation, &[]).await?;
    failures.into_iter().next().map_or(Ok(evaluation), |failure| Err(failure.into()))
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn metric(rule: &str, metric: &str) -> Result<MetricRule, Failure> { Ok(MetricRule { rule: rule.parse()?, metric: metric.to_owned(), origin: ServiceIdentity::default(), .. }) }

pub(crate) async fn gauge(telemetry: &TelemetryStore, deployment: u32, samples: &[(i64, u64)]) -> Result<(), Failure> {
    let origin = ServiceIdentity { name: Some("mail".to_owned()), deployment: Some(deployment.to_string()), ..ServiceIdentity::default() };
    let jobs = samples.iter().flat_map(|&(second, count)| metrics(at(second), None, [Instrument::Gauge.integer("jobs", "{job}", count)]));
    let received = samples.iter().map(|(second, _)| at(*second)).max().ok_or("no sample")?;
    telemetry.record(&Batch::new(origin.attributes(), jobs), received, None).await?;
    Ok(())
}

fn capture(started: i64, completed: i64) -> Capture { Capture { started: at(started), completed: at(completed) } }

fn depth(name: &str) -> Result<MetricRule, Failure> { metric("depth=above:5:0s:3s", name) }
fn rise() -> Result<MetricRule, Failure> { Ok(MetricRule { reading: Reading::Increase, ..metric("restarts=above:2:9s:3s", "jobs")? }) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [THRESHOLDS]

#[property_test]
fn a_threshold_is_decided_once_nothing_before_its_samples_can_change_it(
    #[strategy = select(vec![Some(Side::Above), Some(Side::Below), None])] side: Option<Side>,
    #[strategy = 0..=6_u64] held: u64,
    #[strategy = 0..=6_u64] fresh_for: u64,
    #[strategy = btree_map(0..=12_i64, select(vec![1.0, 1.0, 5.0, 9.0, 9.0, f64::NAN]), 0..7)] samples: BTreeMap<i64, f64>,
) {
    const LIMIT: f64 = 5.0;
    let now = 10_i64;
    let limit = side.map(|side| Limit::new(side, LIMIT, Duration::from_secs(held), Duration::from_secs(fresh_for))).transpose()?;
    let condition = limit.map_or(Threshold::Absent { held: Duration::from_secs(held) }, Threshold::Limit);
    let rule = Rule { name: "depth".to_owned(), severity: Severity::Error, condition };
    let alert = rule.evaluate(BTreeMap::new(), samples.iter().rev().map(|(&second, &value)| (at(second), value)), at(now));

    let mut known = samples.into_iter().filter(|(second, value)| *second <= now && !value.is_nan()).collect::<BTreeMap<_, _>>();
    let latest = known.last_key_value().map(|(&second, _)| second);
    let expected = match side {
        None => (latest, decided(|_| latest.is_none_or(|last| now.abs_diff(last) >= held))),
        Some(side) => {
            let gap =
                (0..=now).rev().find(|second| known.range(..=*second).next_back().zip(known.range(*second + 1..).next()).is_some_and(|((&before, _), (&after, _))| after.abs_diff(before) > fresh_for));
            known.retain(|second, _| gap.is_none_or(|gap| *second > gap));
            let breaches = |second: i64, before: bool| match (known.range(..=second).next_back(), side) {
                (Some((_, value)), Side::Above) => *value > LIMIT,
                (Some((_, value)), Side::Below) => *value < LIMIT,
                (None, _) => before,
            };
            let fresh = latest.filter(|last| now.abs_diff(*last) <= fresh_for);
            let since = latest.and_then(|last| (0..=last).rev().take_while(|second| breaches(*second, false)).last());
            (since, decided(|before| fresh.map_or(before, |last| (0..=held).all(|back| breaches(last.saturating_sub_unsigned(back), before)))))
        }
    };
    prop_assert_eq!((alert.since.map(Timestamp::as_second), alert.state), expected);
}

#[rstest]
#[case::above("queue=above:1000:10m:3m", Limit::new(Side::Above, 1000.0, 10 * MINUTE, 3 * MINUTE).map(Threshold::Limit))]
#[case::below("disk=below:-0.5:0s:1h 30m", Limit::new(Side::Below, -0.5, Duration::ZERO, 90 * MINUTE).map(Threshold::Limit))]
#[case::absent("silent=absent:6h", Ok(Threshold::Absent { held: 360 * MINUTE }))]
fn a_threshold_reads_as_it_is_shown(#[case] text: &str, #[case] condition: Result<Threshold, InvalidSetting>) -> Result<(), Failure> {
    let rule = text.parse::<Rule<Threshold>>()?;
    assert_eq!((rule.to_string().as_str(), rule.condition, rule.severity), (text, condition?, Severity::Warning));
    Ok(())
}

#[rstest]
#[case::name_with_a_colon("late:job=absent:6h", "alert")]
#[case::unknown_side("queue=near:1000:10m:3m", "alert")]
#[case::limit_without_an_order("queue=above:NaN:10m:3m", "limit")]
#[case::above_without_freshness("queue=above:1000:10m", "alert")]
#[case::number_where_a_time_is_due("silent=absent:6", "alert")]
#[case::absence_that_always_fires("silent=absent:0s", "alert")]
fn a_threshold_outside_its_grammar_is_refused(#[case] text: &str, #[case] setting: &str) {
    assert_eq!(text.parse::<Rule<Threshold>>().map_err(|refusal| refusal.setting), Err(setting), "`{text}`");
}

// --- [SERIES]

#[rstest]
#[case::missing_samples(&[(1, 12), (11, 1)], vec![(depth("jobs")?, 1, AlertState::Firing), (depth("jobs")?, 10, AlertState::Undetermined), (depth("jobs")?, 11, AlertState::Clear)])]
#[case::other_metric(&[(1, 12), (2, 12)], vec![(depth("jobs")?, 1, AlertState::Firing), (depth("queues")?, 2, AlertState::Clear)])]
#[case::other_service(&[(1, 12), (2, 12)], vec![
    (depth("jobs")?, 1, AlertState::Firing),
    (MetricRule { origin: ServiceIdentity { name: Some("web".to_owned()), ..ServiceIdentity::default() }, ..depth("jobs")? }, 2, AlertState::Clear)
])]
#[case::excepted_label(&[(1, 12), (2, 12)], vec![
    (depth("jobs")?, 1, AlertState::Firing),
    (MetricRule { except: [("service.name".to_owned(), "mail".to_owned())].into(), ..depth("jobs")? }, 2, AlertState::Clear)
])]
#[case::spread_increase(&[(1, 5), (4, 6), (7, 7), (10, 8)], vec![(rise()?, 10, AlertState::Firing)])]
#[case::restarted_counter(&[(1, 5), (4, 1), (7, 2), (10, 3)], vec![(rise()?, 10, AlertState::Firing)])]
#[case::increase_within_the_limit(&[(1, 5), (4, 5), (7, 6), (10, 7)], vec![(rise()?, 10, AlertState::Clear)])]
#[case::increase_first_seen_in_the_window(&[(4, 5), (7, 6), (10, 7)], vec![(rise()?, 10, AlertState::Undetermined)])]
#[case::gap(&[(1, 5), (4, 5), (10, 6)], vec![(rise()?, 10, AlertState::Undetermined)])]
#[case::gap_after_the_limit(&[(1, 5), (3, 8), (10, 8)], vec![(rise()?, 10, AlertState::Firing)])]
#[tokio::test]
async fn an_alert_on_a_metric_follows_the_samples_its_rule_covers_and_no_missing_one_decides_it(
    #[case] samples: &[(i64, u64)],
    #[case] judged_at: Vec<(MetricRule, i64, AlertState)>,
) -> Result<(), Failure> {
    let site = Site::open(Transport::Webhook).await?;
    let monitor = site.monitor("only");
    gauge(&site.telemetry, 1, samples).await?;
    for (metric, second, state) in judged_at {
        let alerts = judged(&monitor, &metric, second).await?.alerts;
        assert!(alerts.iter().all(|alert| alert.evidence.threshold == metric.rule.condition), "the time of the rule is the one it rose in");
        let recorded = monitor.occurrences(false).await?.first().map(|occurrence| occurrence.state);
        assert_eq!(alerts.first().map(|alert| alert.state).or(recorded), Some(state), "at {second}");
    }
    Ok(())
}

#[tokio::test]
async fn a_series_that_left_the_window_is_absent_until_any_release_reports_it() -> Result<(), Failure> {
    let site = Site::open(Transport::Webhook).await?;
    let (monitor, silent) = (site.monitor("only"), metric("silent=absent:6h", "jobs")?);
    let hour = |hour: i64| 3_600 * hour;
    assert_matches!(&*judged(&monitor, &silent, hour(1)).await?.alerts, [], "a series is not absent before it is first seen");
    for (deployment, sampled) in [(1, 1), (2, 57)] {
        gauge(&site.telemetry, deployment, &[(hour(sampled), 3)]).await?;
    }
    let mut states = Vec::new();
    for now in [2, 6, 7, 56, 57, 63] {
        states.extend(judged(&monitor, &silent, hour(now)).await?.alerts.into_iter().map(|alert| (now, alert.state)));
    }
    let [clear, firing] = [AlertState::Clear, AlertState::Firing];
    assert_eq!(states, [(2, clear), (6, clear), (7, firing), (56, firing), (57, clear), (63, firing)]);

    let mail = BTreeMap::from([("service.name".to_owned(), "mail".to_owned())]);
    let (unread, _) = monitor.store.evaluate_metrics(WEB, slice::from_ref(&silent), &site.telemetry, BTreeSet::from([mail.clone()]), at(hour(64))).await?;
    assert_matches!(&*unread.alerts, [], "a source nobody read says nothing of an absence");
    monitor.store.observe(&Evaluation::<()> { definition: WEB.to_owned(), through: at(hour(64)), coverage: Coverage::Only(mail), .. }, &[]).await?;
    assert_matches!(&*judged(&monitor, &silent, hour(65)).await?.alerts, [], "a subject that was ended is forgotten");
    assert_eq!(monitor.occurrences(false).await?.iter().map(|occurrence| occurrence.state).collect::<Vec<_>>(), [clear; 2]);
    Ok(())
}

// --- [CAPTURES]

#[test]
fn a_fresh_capture_preserves_a_skipped_run_across_an_incomplete_listing() -> Result<(), Failure> {
    let schedule = CaptureSchedule::new(at(17), MINUTE, MINUTE, 2 * MINUTE)?;
    let captures = [capture(137, 138), capture(18, 31)];
    let first = schedule.review(None, Some([capture(18, 31)]), at(40));
    let unread = schedule.review(Some(first), None::<[Capture; 0]>, at(140));
    let gap = schedule.review(Some(unread), Some(captures), at(141));
    let recovered = schedule.review(Some(gap), Some(captures), at(142));
    let later = schedule.review(Some(recovered), Some([capture(197, 202), capture(137, 138)]), at(203));
    assert_eq!([unread, gap, recovered, later].map(|review| (review.state, review.missed)), [
        (AlertState::Undetermined, None),
        (AlertState::Firing, Some(at(77))),
        (AlertState::Clear, Some(at(77))),
        (AlertState::Clear, None)
    ]);
    Ok(())
}

#[test]
fn only_a_due_run_inside_retention_can_be_missed() -> Result<(), Failure> {
    let schedule = |every| CaptureSchedule::new(at(0), every, Duration::from_secs(20), MINUTE);
    let recent = Some([capture(120, 125)]);
    let first = schedule(MINUTE)?.review(None, Some([capture(0, 5)]), at(5));
    let pruned = schedule(MINUTE)?.review(Some(first), recent, at(199));
    let late = schedule(MINUTE)?.review(Some(pruned), recent, at(200));
    let changed = schedule(2 * MINUTE)?.review(Some(pruned), recent, at(200));
    assert_eq!((pruned.state, late.missed, changed.missed), (AlertState::Clear, Some(at(180)), None));
    Ok(())
}
