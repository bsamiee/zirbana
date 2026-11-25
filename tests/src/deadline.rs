//! The deadline of an expiring container where `tend` runs: the record of its deadline file, and its renewal by now plus its time and by the bytes
//! it received (decisions 226 to 228), in `zirbana_planner::deadline`, with no file read and no clock read:
//! - `renewal(record, deadline, container, stats, now)`: the deadline file a sweep writes, a `Record`, from the file it read, the label's deadline,
//!   the container's `zirbana.time` label, and a one-shot `stats`

use core::{assert_matches, iter};
use std::collections::HashMap;

use bollard_stubs::models::{ContainerNetworkStats, ContainerStatsResponse, ContainerSummary};
use jiff::{SignedDuration, Span, Timestamp};
use proptest::prelude::{Strategy as _, any, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use zirbana_planner::deadline::{Record, RenewalError, renewal};
use zirbana_types::{Refusal, Rule};

/// What fails a case before its assertions run.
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

/// A deadline file of 2026-11-24T10:00:00Z, written when the container had received 1000 bytes.
const RECORD: Record = Record { deadline: Timestamp::constant(1_795_514_400, 0), received: 1000 };

/// The deadline of a container's label, 2026-11-26T10:00:00Z, which a deadline file replaces.
const LABEL: Timestamp = Timestamp::constant(1_795_687_200, 0);

/// The instant of a sweep, 2026-11-24T09:30:00Z.
const NOW: Timestamp = Timestamp::constant(1_795_512_600, 0);

/// A listed container renewed by `activity` whose `zirbana.time` label holds this text (decision 212).
fn summary(time: &str) -> ContainerSummary {
    let labels = [("zirbana.lifetime", "expiring"), ("zirbana.renew", "activity"), ("zirbana.time", time)].map(|(key, value)| (key.to_owned(), value.to_owned()));
    ContainerSummary { names: Some(vec!["/zirbana.tools.local.search".to_owned()]), labels: Some(labels.into_iter().collect()), ..ContainerSummary::default() }
}

/// A one-shot `stats` of a container: no networks, or each network with the bytes it received, where the sample states them, and sent.
fn stats(networks: Option<&[(&str, Option<u64>, u64)]>) -> ContainerStatsResponse {
    let networks = networks.map(|networks| {
        networks.iter().map(|(name, received, sent)| ((*name).to_owned(), ContainerNetworkStats { rx_bytes: *received, tx_bytes: Some(*sent), ..ContainerNetworkStats::default() })).collect()
    });
    ContainerStatsResponse { networks, ..ContainerStatsResponse::default() }
}

/// A renewal moves a deadline to the later of itself and now plus the stated time, written only when that moves it by more than 5% of that time (decision 227).
/// Ten seconds' 5% is 500 milliseconds, 21 nanoseconds' is 1.05, and 200 days', past 2^53 nanoseconds, is 10 days.
/// Each file was written at 0 bytes, and the 16385 bytes received since are past the floor.
#[rstest]
#[case::now_plus_time_before_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T08:00:00Z", "1h", _)]
#[case::now_plus_time_at_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T09:00:00Z", "1h", _)]
#[case::ten_seconds_moved_by_exactly_five_percent("2026-11-24T10:00:10Z", "2026-11-24T10:00:00.500Z", "10s", _)]
#[case::ten_seconds_moved_by_a_nanosecond_more("2026-11-24T10:00:10Z", "2026-11-24T10:00:00.500000001Z", "10s", "2026-11-24T10:00:10.500000001Z")]
#[case::one_nanosecond_moved_by_one_nanosecond("2026-11-24T10:00:00Z", "2026-11-24T10:00:00Z", "1ns", "2026-11-24T10:00:00.000000001Z")]
#[case::twenty_one_nanoseconds_moved_by_one("2026-11-24T10:00:00.000000021Z", "2026-11-24T10:00:00.000000001Z", "21ns", _)]
#[case::twenty_one_nanoseconds_moved_by_two("2026-11-24T10:00:00.000000021Z", "2026-11-24T10:00:00.000000002Z", "21ns", "2026-11-24T10:00:00.000000023Z")]
#[case::already_past_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T10:30:00Z", "1h", "2026-11-24T11:30:00Z")]
#[case::two_hundred_days_moved_by_exactly_five_percent("2027-06-12T00:00:00Z", "2026-12-04T00:00:00Z", "200d", _)]
#[case::two_hundred_days_moved_by_a_nanosecond_more("2027-06-12T00:00:00Z", "2026-12-04T00:00:00.000000001Z", "200d", "2027-06-22T00:00:00.000000001Z")]
fn renewal_moves_a_deadline_only_by_more_than_five_percent_of_its_time(
    #[case] deadline: Timestamp,
    #[case] now: Timestamp,
    #[case] time: &str,
    #[case(opt)] want: Option<Timestamp>,
) -> Result<(), Failure> {
    let traffic = stats(Some(&[("zirbana.tools.local", Some(16_385), 0)]));
    let (record, want) = (Record { deadline, received: 0 }, want.map(|next| Record { deadline: next, received: 16_385 }));
    assert_eq!(renewal(Some(&record), LABEL, &summary(time), &traffic, now)?, want, "deadline {deadline}, now {now}, time {time}");
    Ok(())
}

#[test]
fn renewal_reaches_the_last_instant_and_fails_a_nanosecond_past_it() -> Result<(), Failure> {
    let record = Record { deadline: Timestamp::MAX.checked_sub(SignedDuration::from_secs(10))?, received: 0 };
    let (traffic, last) = (stats(Some(&[("zirbana.tools.local", Some(16_385), 0)])), Timestamp::MAX.checked_sub(SignedDuration::from_secs(2))?);
    let want = Record { deadline: Timestamp::MAX, received: 16_385 };
    assert_eq!(renewal(Some(&record), LABEL, &summary("2s"), &traffic, last)?, Some(want), "DESIGN [227]: 2 seconds after {last}");
    assert_matches!(
        renewal(Some(&record), LABEL, &summary("2s"), &traffic, last.checked_add(SignedDuration::from_nanos(1))?),
        Err(RenewalError::Jiff(_)),
        "DESIGN [227]: a nanosecond later is past the last instant"
    );
    Ok(())
}

/// A deadline file as the Docker driver reads and writes it.
#[rstest]
#[case::no_bytes_yet(r#"{"deadline":"2026-11-26T10:00:00Z","received":0}"#, Record { deadline: Timestamp::constant(1_795_687_200, 0), received: 0 })]
// `u64::MAX` bytes, the counter Docker's `rx_bytes` holds.
#[case::most_bytes(r#"{"deadline":"2027-01-01T00:00:00Z","received":18446744073709551615}"#, Record { deadline: Timestamp::constant(1_798_761_600, 0), received: u64::MAX })]
fn deadline_file_holds_the_deadline_and_the_bytes_received(#[case] file: &str, #[case] want: Record) -> Result<(), Failure> {
    assert_eq!(zirbana_document::read::<Record>(file.as_bytes())?, want, "DESIGN [226], the plan's 04.7[02]: {file}");
    assert_eq!(serde_json::to_string(&want)?, file, "DESIGN [226]: the file a sweep writes of {want:?}");
    Ok(())
}

/// The deadline file `RECORD`, of a container renewed by one hour, at `NOW`, whose label's deadline `LABEL` the file's replaces.
#[rstest]
// A container with no network is never renewed by traffic, its networks absent or empty (the plan's 04.7[03]).
#[case::networks_absent(None, None)]
#[case::networks_empty(Some(&[][..]), None)]
#[case::bytes_unchanged(Some(&[("zirbana.tools.local", Some(1000), 50)][..]), None)]
// The bytes of every network are summed: 600 and 400 are the 1000 of the record (DESIGN [228]).
#[case::bytes_unchanged_across_two_networks(Some(&[("zirbana.tools.local", Some(600), 50), ("bridge", Some(400), 50)][..]), None)]
// Sent bytes renew nothing, since a container that polls out would renew itself (DESIGN [228]).
#[case::sent_bytes_alone_changed(Some(&[("zirbana.tools.local", Some(1000), 99_999)][..]), None)]
// One packet of 70 bytes reached an idle container on a bridge every few minutes (`research/this-computer.md` 04[21]).
#[case::an_idle_packet(Some(&[("zirbana.tools.local", Some(1070), 50)][..]), None)]
// "more than 16 KiB" above the record (DESIGN [228]): 16384 bytes above is none, and one byte past it renews.
#[case::at_the_floor(Some(&[("zirbana.tools.local", Some(17_384), 50)][..]), None)]
#[case::a_byte_past_the_floor(Some(&[("zirbana.tools.local", Some(17_385), 50)][..]), Some(("2026-11-24T10:30:00Z", 17_385)))]
#[case::past_the_floor_across_two_networks(Some(&[("zirbana.tools.local", Some(10_000), 50), ("bridge", Some(7_385), 50)][..]), Some(("2026-11-24T10:30:00Z", 17_385)))]
// A restart starts the counters again, so a count a byte below the record is a new baseline that renews nothing (DESIGN [228]).
#[case::a_byte_fewer(Some(&[("zirbana.tools.local", Some(999), 50)][..]), Some(("2026-11-24T10:00:00Z", 999)))]
fn traffic_renews_a_deadline_when_the_bytes_received_pass_the_floor(#[case] networks: Option<&[(&str, Option<u64>, u64)]>, #[case] want: Option<(&str, u64)>) -> Result<(), Failure> {
    let want = want.map(|(deadline, received)| deadline.parse().map(|deadline| Record { deadline, received })).transpose()?;
    assert_eq!(renewal(Some(&RECORD), LABEL, &summary("1h"), &stats(networks), NOW)?, want, "DESIGN [227], [228]: networks {networks:?}");
    Ok(())
}

/// A first sweep records the label's deadline and the bytes its networks received, the bytes its interface took as it came up among them, and
/// renews nothing (DESIGN [228]).
#[rstest]
#[case::bytes_of_an_interface_come_up(&[("zirbana.tools.local", Some(1432), 50)][..], 1432)]
#[case::bytes_past_any_floor(&[("zirbana.tools.local", Some(99_999), 50)][..], 99_999)]
// The bytes of every network sum to the top of the counter at most.
#[case::two_counters_past_the_top(&[("zirbana.tools.local", Some(u64::MAX), 0), ("bridge", Some(1), 0)][..], u64::MAX)]
fn first_sweep_records_the_labels_deadline_and_renews_nothing(#[case] networks: &[(&str, Option<u64>, u64)], #[case] received: u64) -> Result<(), Failure> {
    let want = Record { deadline: LABEL, received };
    assert_eq!(renewal(None, LABEL, &summary("1h"), &stats(Some(networks)), NOW)?, Some(want), "DESIGN [228]: {networks:?}");
    Ok(())
}

/// A renewal past the floor fails on a `zirbana.time` label that reads as no time, or as none above zero (decisions 212 and 227).
#[test]
fn renewal_fails_on_a_time_label_of_no_time_above_zero() {
    let traffic = stats(Some(&[("zirbana.tools.local", Some(17_385), 50)]));
    assert_matches!(renewal(Some(&RECORD), LABEL, &summary("soon"), &traffic, NOW), Err(RenewalError::Jiff(_)), "`zirbana.time` of `soon`");
    assert_matches!(
        renewal(Some(&RECORD), LABEL, &summary("0s"), &traffic, NOW),
        Err(RenewalError::Time(Refusal::Value { rule: Rule::Duration, found })) if found == "0s",
        "`zirbana.time` of `0s`"
    );
}

/// A container with no `zirbana.time` label is renewed by nothing, so no sweep records it, however many bytes it received.
#[test]
fn container_with_no_time_label_records_nothing() -> Result<(), Failure> {
    let container = ContainerSummary { labels: Some(HashMap::from([("zirbana.lifetime".to_owned(), "expiring".to_owned())])), ..ContainerSummary::default() };
    let traffic = stats(Some(&[("zirbana.tools.local", Some(99_999), 50)]));
    assert_eq!((renewal(None, LABEL, &container, &traffic, NOW)?, renewal(Some(&RECORD), LABEL, &container, &traffic, NOW)?), (None, None), "DESIGN [228]");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    /// A renewal writes now plus the stated time exactly when that lies past the deadline by more than 5% of the time, and a renewal of that written
    /// deadline at the same instant writes nothing (decision 227).
    ///
    /// A deadline is drawn as its second and nanosecond from 1938 to 2033, a stated time in nanoseconds below a second, up to 30 days, or between 200
    /// and 400 days past 2^53 nanoseconds, and how far now plus that time lies past the deadline so each band of the decision is reached: not later,
    /// later by up to 5%, within 10 nanoseconds of 5%, past 5%, and past the whole time.
    #[test]
    fn renewal_writes_now_plus_its_time_or_nothing(
        (second, nanosecond, nanoseconds, moved) in (
            -1_000_000_000_i64..=2_000_000_000,
            0_i32..1_000_000_000,
            prop_oneof![1_i128..=999_999_999, 1_000_000_000_i128..=2_592_000_000_000_000, 17_280_000_000_000_000_i128..=34_560_000_000_000_000],
        )
            .prop_flat_map(|(second, nanosecond, time)| {
                let twentieth = time / 20;
                prop_oneof![-time..=0, 0..=twentieth, (twentieth - 10).max(-time)..=twentieth + 10, twentieth + 1..=time.max(twentieth + 1), time + 1..=time * 2]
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

    /// A sample in which a network lacks its received bytes records nothing, on a first sweep or a later one, whatever the other networks received
    /// (decision 228). Each draw builds its map of networks anew, so the network that lacks its bytes is read first in some draws and after others.
    #[test]
    fn sample_lacking_a_networks_received_bytes_records_nothing(received in proptest::collection::vec(any::<u64>(), 0..5), held in any::<bool>()) {
        let networks = iter::zip(["eth0", "eth1", "eth2", "eth3", "eth4"], received.into_iter().map(Some).chain([None])).map(|(name, received)| (name, received, 0));
        let traffic = stats(Some(&networks.collect::<Vec<_>>()));
        prop_assert_eq!(renewal(held.then_some(&RECORD), LABEL, &summary("1h"), &traffic, NOW)?, None, "networks {:?}, file held: {}", traffic.networks, held);
    }
}
