use core::{assert_matches, iter};
use std::collections::HashMap;

use bollard_stubs::models::{ContainerNetworkStats, ContainerStatsResponse, ContainerSummary};
use jiff::{SignedDuration, Span, Timestamp};
use proptest::prelude::{Just, Strategy as _, any, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use zirbana_planner::deadline::{Record, RenewalError, renewal};
use zirbana_types::{Refusal, Rule, read};

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Renewal(#[from] RenewalError),
    #[error(transparent)]
    Record(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

const RECORD: Record = Record { deadline: Timestamp::constant(1_795_514_400, 0), received: 1000 };

const LABEL: Timestamp = Timestamp::constant(1_795_687_200, 0);

const NOW: Timestamp = Timestamp::constant(1_795_512_600, 0);

fn summary(time: &str) -> ContainerSummary {
    let labels = [("zirbana.lifetime", "expiring"), ("zirbana.renew", "activity"), ("zirbana.time", time)].map(|(key, value)| (key.to_owned(), value.to_owned()));
    ContainerSummary { names: Some(vec!["/zirbana.tools.local.search".to_owned()]), labels: Some(labels.into_iter().collect()), ..ContainerSummary::default() }
}

fn stats(networks: Option<&[(&str, Option<u64>, u64)]>) -> ContainerStatsResponse {
    let networks = networks.map(|networks| {
        networks.iter().map(|(name, received, sent)| ((*name).to_owned(), ContainerNetworkStats { rx_bytes: *received, tx_bytes: Some(*sent), ..ContainerNetworkStats::default() })).collect()
    });
    ContainerStatsResponse { networks, ..ContainerStatsResponse::default() }
}

#[test]
fn renewal_reaches_the_last_instant_and_fails_a_nanosecond_past_it() -> Result<(), Failure> {
    let record = Record { deadline: Timestamp::MAX.checked_sub(SignedDuration::from_secs(10))?, received: 0 };
    let (traffic, last) = (stats(Some(&[("zirbana.tools.local", Some(16_385), 0)])), Timestamp::MAX.checked_sub(SignedDuration::from_secs(2))?);
    let want = Record { deadline: Timestamp::MAX, received: 16_385 };
    assert_eq!(renewal(Some(&record), LABEL, &summary("2s"), &traffic, last)?, Some(want), "2 seconds after {last}");
    assert_matches!(
        renewal(Some(&record), LABEL, &summary("2s"), &traffic, last.checked_add(SignedDuration::from_nanos(1))?),
        Err(RenewalError::Jiff(_)),
        "a nanosecond later is past the last instant"
    );
    Ok(())
}

#[test]
fn deadline_file_holds_the_deadline_and_the_bytes_received() -> Result<(), Failure> {
    let (file, want) = (r#"{"deadline":"2026-11-26T10:00:00Z","received":1000}"#, Record { deadline: LABEL, received: 1000 });
    assert_eq!((read::<Record>(file.as_bytes())?, serde_json::to_string(&want)?), (want, file.to_owned()), "the deadline and the bytes received, read and written as one JSON object");
    Ok(())
}

#[rstest]
#[case::networks_absent(None, None)]
#[case::networks_empty(Some(&[][..]), None)]
#[case::bytes_unchanged(Some(&[("zirbana.tools.local", Some(1000), 50)][..]), None)]
#[case::sent_bytes_alone_changed(Some(&[("zirbana.tools.local", Some(1000), 99_999)][..]), None)]
#[case::at_the_floor(Some(&[("zirbana.tools.local", Some(17_384), 50)][..]), None)]
#[case::a_byte_past_the_floor(Some(&[("zirbana.tools.local", Some(17_385), 50)][..]), Some(("2026-11-24T10:30:00Z", 17_385)))]
#[case::past_the_floor_across_two_networks(Some(&[("zirbana.tools.local", Some(10_000), 50), ("bridge", Some(7_385), 50)][..]), Some(("2026-11-24T10:30:00Z", 17_385)))]
#[case::a_byte_fewer(Some(&[("zirbana.tools.local", Some(999), 50)][..]), Some(("2026-11-24T10:00:00Z", 999)))]
fn traffic_renews_a_deadline_when_the_bytes_received_pass_the_floor(#[case] networks: Option<&[(&str, Option<u64>, u64)]>, #[case] want: Option<(&str, u64)>) -> Result<(), Failure> {
    let want = want.map(|(deadline, received)| deadline.parse().map(|deadline| Record { deadline, received })).transpose()?;
    assert_eq!(renewal(Some(&RECORD), LABEL, &summary("1h"), &stats(networks), NOW)?, want, "networks {networks:?}");
    Ok(())
}

#[rstest]
#[case::bytes_past_any_floor(&[("zirbana.tools.local", Some(99_999), 50)][..], 99_999)]
#[case::two_counters_past_the_top(&[("zirbana.tools.local", Some(u64::MAX), 0), ("bridge", Some(1), 0)][..], u64::MAX)]
fn first_sweep_records_the_labels_deadline_and_renews_nothing(#[case] networks: &[(&str, Option<u64>, u64)], #[case] received: u64) -> Result<(), Failure> {
    let want = Record { deadline: LABEL, received };
    assert_eq!(renewal(None, LABEL, &summary("1h"), &stats(Some(networks)), NOW)?, Some(want), "{networks:?}");
    Ok(())
}

#[test]
fn renewal_fails_on_a_time_label_of_no_time_above_zero() {
    let traffic = stats(Some(&[("zirbana.tools.local", Some(17_385), 50)]));
    assert_matches!(
        renewal(Some(&RECORD), LABEL, &summary("soon"), &traffic, NOW),
        Err(RenewalError::Time(Refusal::Value { rule: Rule::Duration, found })) if found == "soon",
        "`zirbana.time` of `soon`"
    );
    assert_matches!(
        renewal(Some(&RECORD), LABEL, &summary("0s"), &traffic, NOW),
        Err(RenewalError::Time(Refusal::Value { rule: Rule::Duration, found })) if found == "0s",
        "`zirbana.time` of `0s`"
    );
}

#[test]
fn container_with_no_time_label_records_nothing() -> Result<(), Failure> {
    let container = ContainerSummary { labels: Some(HashMap::from([("zirbana.lifetime".to_owned(), "expiring".to_owned())])), ..ContainerSummary::default() };
    let traffic = stats(Some(&[("zirbana.tools.local", Some(99_999), 50)]));
    assert_eq!((renewal(None, LABEL, &container, &traffic, NOW)?, renewal(Some(&RECORD), LABEL, &container, &traffic, NOW)?), (None, None), "no `zirbana.time` label, so no record");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    #[test]
    fn renewal_writes_now_plus_its_time_or_nothing(
        (second, nanosecond, nanoseconds, moved) in (
            -1_000_000_000_i64..=2_000_000_000,
            0_i32..1_000_000_000,
            prop_oneof![1_i128..=999_999_999, 1_000_000_000_i128..=2_592_000_000_000_000, 17_280_000_000_000_000_i128..=34_560_000_000_000_000],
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
        let (now, time) = (later.checked_sub(span)?, summary(&Span::try_from(span)?.to_string()));
        let traffic = stats(Some(&[("zirbana.tools.local", Some(16_385), 0)]));
        let [held, written] = [deadline, later].map(|deadline| Record { deadline, received: 0 });
        let want = (moved * 20 > nanoseconds).then_some(Record { deadline: later, received: 16_385 });
        prop_assert_eq!(renewal(Some(&held), LABEL, &time, &traffic, now)?, want, "deadline {}, now {}, time {}ns", deadline, now, nanoseconds);
        prop_assert_eq!(renewal(Some(&written), LABEL, &time, &traffic, now)?, None, "a second renewal of {} at {}", later, now);
    }

    #[test]
    fn sample_lacking_a_networks_received_bytes_records_nothing(received in proptest::collection::vec(any::<u64>(), 0..5), held in any::<bool>()) {
        let networks = iter::zip(["eth0", "eth1", "eth2", "eth3", "eth4"], received.into_iter().map(Some).chain([None])).map(|(name, received)| (name, received, 0));
        let traffic = stats(Some(&networks.collect::<Vec<_>>()));
        prop_assert_eq!(renewal(held.then_some(&RECORD), LABEL, &summary("1h"), &traffic, NOW)?, None, "networks {:?}, file held: {}", traffic.networks, held);
    }
}
