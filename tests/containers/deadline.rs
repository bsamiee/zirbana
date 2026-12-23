use core::assert_matches;

use bollard::models::ContainerSummary;
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::{Just, Strategy, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::expiry::Deadline;
use zirbana_docker::{DockerError, Label};

use super::Failure;

// --- [CONSTANTS] -----------------------------------------------------------------------

const RECORD: Deadline = Deadline { at: Timestamp::constant(1_795_514_400, 0), accepted: 12 };

const NOW: Timestamp = Timestamp::constant(1_795_512_600, 0);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn container(labels: &[(Label, &str)]) -> ContainerSummary {
    let labels = labels.iter().map(|(key, value)| (NAMESPACE.key(*key), (*value).to_owned())).collect();
    ContainerSummary { labels: Some(labels), ..ContainerSummary::default() }
}

fn recorded(want: Option<(&str, u64)>) -> Result<Option<Deadline>, jiff::Error> { want.map(|(stated, accepted)| stated.parse().map(|at| Deadline { at, accepted })).transpose() }

// --- [TRAFFIC]

#[rstest]
#[case::no_connection_since_the_record(Some(12), None)]
#[case::count_below_the_record(Some(3), Some(("2026-11-24T10:00:00Z", 3)))]
#[case::unsampled(None, None)]
fn held_deadline_moves_once_the_container_accepted_a_connection_since_the_record(#[case] accepted: Option<u64>, #[case] want: Option<(&str, u64)>) -> Result<(), Failure> {
    let labelled = container(&[(Label::Time, "1h"), (Label::Deadline, "2026-11-26T10:00:00Z")]);
    assert_eq!(Deadline::renewed(Some(&RECORD), &NAMESPACE, &labelled, accepted, NOW)?, recorded(want)?, "record of 12 connections to 10:00, an hour's time at 09:30, {accepted:?} accepted");
    Ok(())
}

#[rstest]
#[case::labelled(&[(Label::Time, "1h"), (Label::Deadline, "2026-11-26T10:00:00Z")][..], Some(("2026-11-26T10:00:00Z", 99)))]
#[case::deadline_label_unreadable(&[(Label::Time, "1h"), (Label::Deadline, "soon")][..], None)]
#[case::time_label_absent(&[(Label::Deadline, "2026-11-26T10:00:00Z")][..], None)]
fn first_sweep_records_the_labels_deadline_and_renews_nothing(#[case] labels: &[(Label, &str)], #[case] want: Option<(&str, u64)>) -> Result<(), Failure> {
    assert_eq!(Deadline::renewed(None, &NAMESPACE, &container(labels), Some(99), NOW)?, recorded(want)?, "no deadline file, 99 accepted, labels {labels:?}");
    Ok(())
}

// --- [REFUSALS]

#[rstest]
#[case::word_on_a_first_sweep(None, "soon")]
#[case::zero_past_the_record(Some(&RECORD), "0s")]
fn time_label_of_no_time_above_zero_is_refused(#[case] record: Option<&Deadline>, #[case] time: &str) {
    let labelled = container(&[(Label::Time, time), (Label::Deadline, "2026-11-26T10:00:00Z")]);
    assert_matches!(Deadline::renewed(record, &NAMESPACE, &labelled, Some(13), NOW), Err(DockerError::Deadline(_)), "`zirbana.time` of `{time}`, deadline file {record:?}");
}

#[tokio::test]
async fn a_missing_deadline_record_differs_from_an_unreadable_existing_record() -> Result<(), Failure> {
    let home = tempfile::tempdir()?;
    let file = home.path().join("deadline.json");
    assert_eq!(Deadline::read(&file).await?, None);
    let text = r#"{"at":"2026-11-26T10:00:00Z","accepted":13}"#;
    fs_err::write(&file, text)?;
    assert_eq!(Deadline::read(&file).await?, recorded(Some(("2026-11-26T10:00:00Z", 13)))?);
    fs_err::write(&file, r#"{"at":"2026-11-26T10:00:00Z","accepted":"13"}"#)?;
    assert_matches!(Deadline::read(&file).await,
        Err(DockerError::Decode { subject, source }) if subject == file.display().to_string() && source.path().to_string() == "accepted");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    #[test]
    fn new_connections_update_the_watermark_and_never_shorten_the_deadline(
        (second, nanosecond, nanoseconds, moved) in (
            -1_000_000_000_i64..=2_000_000_000,
            0_i32..1_000_000_000,
            prop_oneof![1_i128..=999_999, 1_000_000_i128..=2_592_000_000_000, 17_280_000_000_000_i128..=34_560_000_000_000].prop_map(|microseconds| microseconds * 1_000),
        )
            .prop_flat_map(|(second, nanosecond, time)| {
                prop_oneof![-time..=-1, Just(0), Just(1), 2..=time * 2].prop_map(move |moved| (second, nanosecond, time, moved))
            }),
    ) {
        let deadline = Timestamp::new(second, nanosecond)?;
        let span = SignedDuration::from_nanos_i128(nanoseconds);
        let later = deadline.checked_add(SignedDuration::from_nanos_i128(moved))?;
        let (now, labelled) = (later.checked_sub(span)?, container(&[(Label::Time, span.to_string().as_str())]));
        let held = Deadline { at: deadline, accepted: 0 };
        let written = Deadline { at: deadline.max(later), accepted: 1 };
        let next = Deadline::renewed(Some(&held), &NAMESPACE, &labelled, Some(1), now)?;
        prop_assert_eq!(next.as_ref(), Some(&written), "deadline {}, now {}, time {}ns", deadline, now, nanoseconds);
        prop_assert_eq!(Deadline::renewed(Some(&written), &NAMESPACE, &labelled, Some(1), now)?, None, "a second sweep at {} with {} already recorded", now, written.at);
    }
}
