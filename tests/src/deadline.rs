//! The deadline of an expiring container where `tend` runs: the record of its deadline file, and its renewal by now plus its time and by the bytes
//! it received (decisions 226 to 228), in `zirbana_planner::deadline`, with no file read and no clock read:
//! - `renewal(record, deadline, container, stats, now)`: the deadline file a sweep writes, a `Record`, from the file it read, the label's deadline,
//!   the container's `zirbana.time` label, and a one-shot `stats`

use core::{assert_matches, iter};
use std::collections::HashMap;

use bollard_stubs::models::{ContainerNetworkStats, ContainerStatsResponse, ContainerSummary};
use jiff::{SignedDuration, Span, Timestamp};
use proptest::prelude::{Just, Strategy as _, any, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use zirbana_planner::deadline::{Record, RenewalError, renewal};
use zirbana_types::{Refusal, Rule, read};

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

/// A deadline file as the Docker driver reads and writes it (decision 226), its deadline `LABEL`.
#[test]
fn deadline_file_holds_the_deadline_and_the_bytes_received() -> Result<(), Failure> {
    let (file, want) = (r#"{"deadline":"2026-11-26T10:00:00Z","received":1000}"#, Record { deadline: LABEL, received: 1000 });
    assert_eq!((read::<Record>(file.as_bytes())?, serde_json::to_string(&want)?), (want, file.to_owned()), "DESIGN [226], the plan's 04.7[02]");
    Ok(())
}

/// The deadline file `RECORD`, of a container renewed by one hour, at `NOW`, whose label's deadline `LABEL` the file's replaces.
#[rstest]
// A container with no network is never renewed by traffic, its networks absent or empty (the plan's 04.7[03]).
#[case::networks_absent(None, None)]
#[case::networks_empty(Some(&[][..]), None)]
#[case::bytes_unchanged(Some(&[("zirbana.tools.local", Some(1000), 50)][..]), None)]
// Sent bytes renew nothing, since a container that polls out would renew itself (DESIGN [228]).
#[case::sent_bytes_alone_changed(Some(&[("zirbana.tools.local", Some(1000), 99_999)][..]), None)]
// "more than 16 KiB" above the record (DESIGN [228]): 16384 bytes above is none, and one byte past it renews.
#[case::at_the_floor(Some(&[("zirbana.tools.local", Some(17_384), 50)][..]), None)]
#[case::a_byte_past_the_floor(Some(&[("zirbana.tools.local", Some(17_385), 50)][..]), Some(("2026-11-24T10:30:00Z", 17_385)))]
// The bytes of every network are summed, neither alone past the floor (DESIGN [228]).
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
    /// later by up to 5%, exactly 5% of the time rounded down and a nanosecond past it, past 5%, and past the whole time, now then lying past the
    /// deadline.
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

    /// A sample in which a network lacks its received bytes records nothing, on a first sweep or a later one, whatever the other networks received
    /// (decision 228). Each draw builds its map of networks anew, so the network that lacks its bytes is read first in some draws and after others.
    #[test]
    fn sample_lacking_a_networks_received_bytes_records_nothing(received in proptest::collection::vec(any::<u64>(), 0..5), held in any::<bool>()) {
        let networks = iter::zip(["eth0", "eth1", "eth2", "eth3", "eth4"], received.into_iter().map(Some).chain([None])).map(|(name, received)| (name, received, 0));
        let traffic = stats(Some(&networks.collect::<Vec<_>>()));
        prop_assert_eq!(renewal(held.then_some(&RECORD), LABEL, &summary("1h"), &traffic, NOW)?, None, "networks {:?}, file held: {}", traffic.networks, held);
    }
}
