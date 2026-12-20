use core::assert_matches;

use bollard_stubs::models::ContainerSummary;
use jiff::{SignedDuration, Span, Timestamp};
use proptest::prelude::{Just, Strategy, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use zirbana_docker::deadline::{Record, renewal};
use zirbana_docker::error::DockerError;
use zirbana_docker::project::Label;
use zirbana_document::error::{Refusal, Rule};

// --- [CONSTANTS] -----------------------------------------------------------------------

const RECORD: Record = Record { deadline: Timestamp::constant(1_795_514_400, 0), accepted: 12 };

const NOW: Timestamp = Timestamp::constant(1_795_512_600, 0);

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn container(labels: &[(Label, &str)]) -> ContainerSummary {
    let labels = labels.iter().map(|(key, value)| (key.to_string(), (*value).to_owned())).collect();
    ContainerSummary { labels: Some(labels), ..ContainerSummary::default() }
}

fn recorded(want: Option<(&str, u64)>) -> Result<Option<Record>, jiff::Error> { want.map(|(stated, accepted)| stated.parse().map(|deadline| Record { deadline, accepted })).transpose() }

// --- [TRAFFIC]

#[rstest]
#[case::no_connection_since_the_record(Some(12), None)]
#[case::one_connection_since_the_record(Some(13), Some(("2026-11-24T10:30:00Z", 13)))]
#[case::count_below_the_record(Some(3), Some(("2026-11-24T10:00:00Z", 3)))]
#[case::unsampled(None, None)]
fn held_deadline_moves_once_the_container_accepted_a_connection_since_the_record(#[case] accepted: Option<u64>, #[case] want: Option<(&str, u64)>) -> Result<(), Failure> {
    let labelled = container(&[(Label::Time, "1h"), (Label::Deadline, "2026-11-26T10:00:00Z")]);
    assert_eq!(renewal(Some(&RECORD), &labelled, accepted, NOW)?, recorded(want)?, "record of 12 connections to 10:00, an hour's time at 09:30, {accepted:?} accepted");
    Ok(())
}

#[rstest]
#[case::labelled(&[(Label::Time, "1h"), (Label::Deadline, "2026-11-26T10:00:00Z")][..], Some(("2026-11-26T10:00:00Z", 99)))]
#[case::deadline_label_unreadable(&[(Label::Time, "1h"), (Label::Deadline, "soon")][..], None)]
#[case::deadline_label_absent(&[(Label::Time, "1h")][..], None)]
#[case::time_label_absent(&[(Label::Deadline, "2026-11-26T10:00:00Z")][..], None)]
fn first_sweep_records_the_labels_deadline_and_renews_nothing(#[case] labels: &[(Label, &str)], #[case] want: Option<(&str, u64)>) -> Result<(), Failure> {
    assert_eq!(renewal(None, &container(labels), Some(99), NOW)?, recorded(want)?, "no deadline file, 99 accepted, labels {labels:?}");
    Ok(())
}

// --- [REFUSALS]

#[rstest]
#[case::word_on_a_first_sweep(None, "soon")]
#[case::zero_past_the_record(Some(&RECORD), "0s")]
fn time_label_of_no_time_above_zero_is_refused(#[case] record: Option<&Record>, #[case] time: &str) {
    let labelled = container(&[(Label::Time, time), (Label::Deadline, "2026-11-26T10:00:00Z")]);
    assert_matches!(
        renewal(record, &labelled, Some(13), NOW),
        Err(DockerError::Time(refused)) if matches!(refused.as_ref(), Refusal::Value { rule: Rule::Duration, found } if found == time),
        "`zirbana.time` of `{time}`, deadline file {record:?}"
    );
}

#[tokio::test]
async fn a_missing_deadline_record_differs_from_an_unreadable_existing_record() -> Result<(), Failure> {
    let home = tempfile::tempdir()?;
    let file = home.path().join("deadline.json");
    assert_eq!(zirbana_docker::deadline::held(&file).await?, None);
    let text = r#"{"deadline":"2026-11-26T10:00:00Z","accepted":13}"#;
    fs_err::write(&file, text)?;
    assert_eq!(zirbana_docker::deadline::held(&file).await?, recorded(Some(("2026-11-26T10:00:00Z", 13)))?);
    fs_err::write(&file, text.replace("13", "\"13\""))?;
    assert_matches!(zirbana_docker::deadline::held(&file).await,
        Err(DockerError::Unread { file: path, source }) if path == file && source.path().to_string() == "accepted");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    #[test]
    fn renewal_is_written_whenever_it_moves_the_deadline_later(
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
        let (now, labelled) = (later.checked_sub(span)?, container(&[(Label::Time, Span::try_from(span)?.to_string().as_str())]));
        let [held, written] = [deadline, later].map(|deadline| Record { deadline, accepted: 0 });
        let want = (moved > 0).then_some(Record { deadline: later, accepted: 1 });
        prop_assert_eq!(renewal(Some(&held), &labelled, Some(1), now)?, want, "deadline {}, now {}, time {}ns", deadline, now, nanoseconds);
        prop_assert_eq!(renewal(Some(&written), &labelled, Some(1), now)?, None, "a second renewal of {} at {}", later, now);
    }
}
