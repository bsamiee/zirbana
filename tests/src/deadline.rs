use core::assert_matches;

use bollard_stubs::models::{ContainerNetworkStats, ContainerStatsResponse, ContainerSummary};
use jiff::{SignedDuration, Span, Timestamp};
use proptest::prelude::{Just, Strategy as _, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use zirbana_planner::PlanError;
use zirbana_planner::docker::Label;
use zirbana_planner::docker::deadline::{Record, renewal};
use zirbana_types::{Refusal, Rule, read};

// --- [CONSTANTS] -----------------------------------------------------------------------

const RECORD: Record = Record { deadline: Timestamp::constant(1_795_514_400, 0), received: 1000 };

const NOW: Timestamp = Timestamp::constant(1_795_512_600, 0);

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error(transparent)]
    Record(#[from] serde_path_to_error::Error<serde_json::Error>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn container(labels: &[(Label, &str)]) -> ContainerSummary {
    let labels = labels.iter().map(|(key, value)| (key.to_string(), (*value).to_owned())).collect();
    ContainerSummary { labels: Some(labels), ..ContainerSummary::default() }
}

fn stats(networks: Option<&[(&str, Option<u64>, u64)]>) -> ContainerStatsResponse {
    let networks = networks.map(|stated| {
        stated.iter().map(|(name, received, sent)| ((*name).to_owned(), ContainerNetworkStats { rx_bytes: *received, tx_bytes: Some(*sent), ..ContainerNetworkStats::default() })).collect()
    });
    ContainerStatsResponse { networks, ..ContainerStatsResponse::default() }
}

fn recorded(want: Option<(&str, u64)>) -> Result<Option<Record>, jiff::Error> { want.map(|(stated, received)| stated.parse().map(|deadline| Record { deadline, received })).transpose() }

// --- [RECORD]

#[test]
fn deadline_file_reads_as_the_deadline_and_the_bytes_received() -> Result<(), Failure> {
    let file = br#"{"deadline":"2026-11-24T10:00:00Z","received":1000}"#;
    assert_eq!(read::<Record>(file)?, RECORD, "the file's two fields, an RFC 3339 deadline and a count of bytes");
    Ok(())
}

// --- [TRAFFIC]

#[rstest]
#[case::at_16_kib_past_the_record(Some(&[("bridge", Some(17_384), 50)][..]), None)]
#[case::a_byte_past_16_kib(Some(&[("bridge", Some(17_385), 50)][..]), Some(("2026-11-24T10:30:00Z", 17_385)))]
#[case::summed_across_networks(Some(&[("bridge", Some(10_000), 50), ("tools", Some(7_385), 50)][..]), Some(("2026-11-24T10:30:00Z", 17_385)))]
#[case::sent_bytes_alone(Some(&[("bridge", Some(1000), 99_999)][..]), None)]
#[case::count_below_the_record(Some(&[("bridge", Some(999), 50)][..]), Some(("2026-11-24T10:00:00Z", 999)))]
#[case::counters_past_the_top(Some(&[("bridge", Some(u64::MAX), 0), ("tools", Some(1), 0)][..]), Some(("2026-11-24T10:30:00Z", u64::MAX)))]
#[case::networks_absent(None, None)]
#[case::networks_empty(Some(&[][..]), None)]
#[case::a_network_lacking_received_bytes(Some(&[("bridge", Some(99_999), 50), ("tools", None, 50)][..]), None)]
fn held_deadline_moves_once_the_bytes_received_pass_16_kib(#[case] networks: Option<&[(&str, Option<u64>, u64)]>, #[case] want: Option<(&str, u64)>) -> Result<(), Failure> {
    let labelled = container(&[(Label::Time, "1h"), (Label::Deadline, "2026-11-26T10:00:00Z")]);
    assert_eq!(renewal(Some(&RECORD), &labelled, &stats(networks), NOW)?, recorded(want)?, "record of 1000 bytes to 10:00, an hour's time at 09:30, networks {networks:?}");
    Ok(())
}

#[rstest]
#[case::labelled(&[(Label::Time, "1h"), (Label::Deadline, "2026-11-26T10:00:00Z")][..], &[("bridge", Some(99_999), 50)][..], Some(("2026-11-26T10:00:00Z", 99_999)))]
#[case::deadline_label_unreadable(&[(Label::Time, "1h"), (Label::Deadline, "soon")][..], &[("bridge", Some(99_999), 50)][..], None)]
#[case::deadline_label_absent(&[(Label::Time, "1h")][..], &[("bridge", Some(99_999), 50)][..], None)]
#[case::time_label_absent(&[(Label::Deadline, "2026-11-26T10:00:00Z")][..], &[("bridge", Some(99_999), 50)][..], None)]
fn first_sweep_records_the_labels_deadline_and_renews_nothing(
    #[case] labels: &[(Label, &str)],
    #[case] networks: &[(&str, Option<u64>, u64)],
    #[case] want: Option<(&str, u64)>,
) -> Result<(), Failure> {
    assert_eq!(renewal(None, &container(labels), &stats(Some(networks)), NOW)?, recorded(want)?, "no deadline file, labels {labels:?}, networks {networks:?}");
    Ok(())
}

// --- [REFUSALS]

#[rstest]
#[case::word_on_a_first_sweep(None, "soon")]
#[case::zero_past_16_kib(Some(&RECORD), "0s")]
fn time_label_of_no_time_above_zero_is_refused(#[case] record: Option<&Record>, #[case] time: &str) {
    let labelled = container(&[(Label::Time, time), (Label::Deadline, "2026-11-26T10:00:00Z")]);
    assert_matches!(
        renewal(record, &labelled, &stats(Some(&[("bridge", Some(17_385), 50)])), NOW),
        Err(PlanError::Time(Refusal::Value { rule: Rule::Duration, found })) if found == time,
        "`zirbana.time` of `{time}`, deadline file {record:?}"
    );
}

#[test]
fn renewal_reaches_the_last_instant_and_is_refused_a_nanosecond_past_it() -> Result<(), Failure> {
    let record = Record { deadline: Timestamp::MAX.checked_sub(SignedDuration::from_secs(10))?, received: 0 };
    let (labelled, traffic) = (container(&[(Label::Time, "2s")]), stats(Some(&[("bridge", Some(16_385), 0)])));
    let last = Timestamp::MAX.checked_sub(SignedDuration::from_secs(2))?;
    assert_eq!(renewal(Some(&record), &labelled, &traffic, last)?, Some(Record { deadline: Timestamp::MAX, received: 16_385 }), "2 seconds after {last}");
    assert_matches!(
        renewal(Some(&record), &labelled, &traffic, last.checked_add(SignedDuration::from_nanos(1))?),
        Err(PlanError::Instant(jiff::Error { .. })),
        "2 seconds and a nanosecond after {last}"
    );
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    #[test]
    fn renewal_is_written_only_when_it_moves_the_deadline_by_more_than_5_percent_of_its_time(
        (second, nanosecond, nanoseconds, moved) in (
            -1_000_000_000_i64..=2_000_000_000,
            0_i32..1_000_000_000,
            prop_oneof![1_i128..=999_999, 1_000_000_i128..=2_592_000_000_000, 17_280_000_000_000_i128..=34_560_000_000_000].prop_map(|microseconds| microseconds * 1_000),
        )
            .prop_flat_map(|(second, nanosecond, time)| {
                let twentieth = time / 20;
                prop_oneof![-time..=0, 0..=twentieth, Just(twentieth), Just(twentieth + 1), twentieth + 1..=time.max(twentieth + 1), time + 1..=time * 2]
                    .prop_map(move |moved| (second, nanosecond, time, moved))
            }),
    ) {
        let deadline = Timestamp::new(second, nanosecond)?;
        let span = SignedDuration::from_nanos_i128(nanoseconds);
        let later = deadline.checked_add(SignedDuration::from_nanos_i128(moved))?;
        let (now, labelled) = (later.checked_sub(span)?, container(&[(Label::Time, Span::try_from(span)?.to_string().as_str())]));
        let traffic = stats(Some(&[("bridge", Some(16_385), 0)]));
        let [held, written] = [deadline, later].map(|deadline| Record { deadline, received: 0 });
        let want = (moved * 100 > nanoseconds * 5).then_some(Record { deadline: later, received: 16_385 });
        prop_assert_eq!(renewal(Some(&held), &labelled, &traffic, now)?, want, "deadline {}, now {}, time {}ns", deadline, now, nanoseconds);
        prop_assert_eq!(renewal(Some(&written), &labelled, &traffic, now)?, None, "a second renewal of {} at {}", later, now);
    }
}
