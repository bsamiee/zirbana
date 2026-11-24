//! The deadline of an expiring container where `tend` runs: the record of its deadline file, and its renewal by now plus its time and by the bytes
//! it received (decisions 226 to 228), in `zirbana_planner::deadline`, with no file read and no clock read:
//! - `renewal(record, deadline, container, stats, now)`: the deadline file a sweep writes, a `Record`, from the file it read, the label's deadline,
//!   the container's `zirbana.time` label, and a one-shot `stats`

use core::assert_matches;
use std::collections::HashMap;

use bollard_stubs::models::{ContainerNetworkStats, ContainerStatsResponse, ContainerSummary};
use jiff::{SignedDuration, Span, Timestamp, ToSpan as _};
use proptest::prelude::{Strategy as _, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use zirbana_planner::deadline::{Record, RenewalError, renewal};
use zirbana_types::{Duration, Refusal};

/// What fails a case before its assertions run.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Renewal(#[from] RenewalError),
    #[error(transparent)]
    Record(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// A renewal moves a deadline to the later of itself and now plus the stated time, written only when that moves it by more than 5% of that time (decision 227).
/// Ten seconds' 5% is 500 milliseconds, 21 nanoseconds' is 1.05, and 200 days', past 2^53 nanoseconds, is 10 days.
#[rstest]
#[case::now_plus_time_before_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T08:00:00Z", 1.hour(), _)]
#[case::now_plus_time_at_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T09:00:00Z", 1.hour(), _)]
#[case::ten_seconds_moved_by_exactly_five_percent("2026-11-24T10:00:10Z", "2026-11-24T10:00:00.500Z", 10.seconds(), _)]
#[case::ten_seconds_moved_by_a_nanosecond_more("2026-11-24T10:00:10Z", "2026-11-24T10:00:00.500000001Z", 10.seconds(), "2026-11-24T10:00:10.500000001Z")]
#[case::one_nanosecond_moved_by_one_nanosecond("2026-11-24T10:00:00Z", "2026-11-24T10:00:00Z", 1.nanosecond(), "2026-11-24T10:00:00.000000001Z")]
#[case::twenty_one_nanoseconds_moved_by_one("2026-11-24T10:00:00.000000021Z", "2026-11-24T10:00:00.000000001Z", 21.nanoseconds(), _)]
#[case::twenty_one_nanoseconds_moved_by_two("2026-11-24T10:00:00.000000021Z", "2026-11-24T10:00:00.000000002Z", 21.nanoseconds(), "2026-11-24T10:00:00.000000023Z")]
#[case::already_past_the_deadline("2026-11-24T10:00:00Z", "2026-11-24T10:30:00Z", 1.hour(), "2026-11-24T11:30:00Z")]
#[case::two_hundred_days_moved_by_exactly_five_percent("2027-06-12T00:00:00Z", "2026-12-04T00:00:00Z", 200.days(), _)]
#[case::two_hundred_days_moved_by_a_nanosecond_more("2027-06-12T00:00:00Z", "2026-12-04T00:00:00.000000001Z", 200.days(), "2027-06-22T00:00:00.000000001Z")]
fn renewal_moves_a_deadline_only_by_more_than_five_percent_of_its_time(
    #[case] deadline: Timestamp,
    #[case] now: Timestamp,
    #[case] time: Span,
    #[case(opt)] want: Option<Timestamp>,
) -> Result<(), Failure> {
    assert_eq!(renewed(deadline, now, Duration::try_from(time)?)?, want, "deadline {deadline}, now {now}, time {time}");
    Ok(())
}

#[test]
fn renewal_reaches_the_last_instant_and_fails_a_nanosecond_past_it() -> Result<(), Failure> {
    let (deadline, time) = (Timestamp::MAX.checked_sub(SignedDuration::from_secs(10))?, Duration::try_from(2.seconds())?);
    let last = Timestamp::MAX.checked_sub(SignedDuration::from_secs(2))?;
    assert_eq!(renewed(deadline, last, time)?, Some(Timestamp::MAX), "DESIGN [227]: 2 seconds after {last}, 10 past the deadline");
    assert_matches!(
        renewed(deadline, last.checked_add(SignedDuration::from_nanos(1))?, time),
        Err(Failure::Renewal(RenewalError::Jiff(_))),
        "DESIGN [227]: a nanosecond later is past the last instant"
    );
    Ok(())
}

#[rstest]
#[case::no_bytes_yet(r#"{"deadline":"2026-11-26T10:00:00Z","received":0}"#, Record { deadline: Timestamp::constant(1_795_687_200, 0), received: 0 })]
// `u64::MAX` bytes, the counter Docker's `rx_bytes` holds.
#[case::most_bytes(r#"{"deadline":"2027-01-01T00:00:00Z","received":18446744073709551615}"#, Record { deadline: Timestamp::constant(1_798_761_600, 0), received: u64::MAX })]
fn deadline_file_holds_the_deadline_and_the_bytes_received(#[case] file: &str, #[case] want: Record) -> Result<(), Failure> {
    assert_eq!(serde_path_to_error::deserialize::<_, Record>(&mut serde_json::Deserializer::from_str(file))?, want, "DESIGN [226], the plan's 04.7[02]: {file}");
    assert_eq!(serde_json::to_string(&want)?, file, "DESIGN [226]: the file a sweep writes of {want:?}");
    Ok(())
}

/// A listed container renewed by `activity` whose `zirbana.time` label holds this text (decision 212).
fn summary(time: &str) -> ContainerSummary {
    let labels = [("zirbana.lifetime", "expiring"), ("zirbana.renew", "activity"), ("zirbana.time", time)].map(|(key, value)| (key.to_owned(), value.to_owned()));
    ContainerSummary { names: Some(vec!["/zirbana.tools.local.search".to_owned()]), labels: Some(labels.into_iter().collect()), ..ContainerSummary::default() }
}

/// A one-shot `stats` of a container: no networks, or each network with the bytes it received and sent.
fn stats(networks: Option<&[(&str, u64, u64)]>) -> ContainerStatsResponse {
    let networks = networks.map(|networks| {
        networks.iter().map(|(name, received, sent)| ((*name).to_owned(), ContainerNetworkStats { rx_bytes: Some(*received), tx_bytes: Some(*sent), ..ContainerNetworkStats::default() })).collect()
    });
    ContainerStatsResponse { networks, ..ContainerStatsResponse::default() }
}

/// A deadline file of 2026-11-24T10:00:00Z, written when the container had received 1000 bytes, of a container renewed by one hour, whose label's
/// deadline of 2026-11-26T10:00:00Z the file's replaces.
#[rstest]
// A container with no network is never renewed by traffic, its networks absent or empty (the plan's 04.7[03]).
#[case::networks_absent(None, "2026-11-24T09:30:00Z", None)]
#[case::networks_empty(Some(&[][..]), "2026-11-24T09:30:00Z", None)]
#[case::bytes_unchanged(Some(&[("zirbana.tools.local", 1000, 50)][..]), "2026-11-24T09:30:00Z", None)]
// The bytes of every network are summed: 600 and 400 are the 1000 of the record (DESIGN [228]).
#[case::bytes_unchanged_across_two_networks(Some(&[("zirbana.tools.local", 600, 50), ("bridge", 400, 50)][..]), "2026-11-24T09:30:00Z", None)]
// Sent bytes renew nothing, since a container that polls out would renew itself (DESIGN [228]).
#[case::sent_bytes_alone_changed(Some(&[("zirbana.tools.local", 1000, 99_999)][..]), "2026-11-24T09:30:00Z", None)]
// One packet of 70 bytes reached an idle container on a bridge every few minutes (`research/this-computer.md` 04[21]).
#[case::an_idle_packet(Some(&[("zirbana.tools.local", 1070, 50)][..]), "2026-11-24T09:30:00Z", None)]
// "more than 16 KiB" above the record (DESIGN [228]): 16384 bytes above is none, and one byte past it renews.
#[case::at_the_floor(Some(&[("zirbana.tools.local", 17_384, 50)][..]), "2026-11-24T09:30:00Z", None)]
#[case::a_byte_past_the_floor(Some(&[("zirbana.tools.local", 17_385, 50)][..]), "2026-11-24T09:30:00Z", Some(("2026-11-24T10:30:00Z", 17_385)))]
#[case::past_the_floor_across_two_networks(Some(&[("zirbana.tools.local", 10_000, 50), ("bridge", 7_385, 50)][..]), "2026-11-24T09:30:00Z", Some(("2026-11-24T10:30:00Z", 17_385)))]
// A restart starts the counters again, so a lower count is a new baseline that renews nothing (DESIGN [228]).
#[case::fewer_bytes(Some(&[("zirbana.tools.local", 200, 50)][..]), "2026-11-24T09:30:00Z", Some(("2026-11-24T10:00:00Z", 200)))]
// Now plus an hour is the deadline itself, which `renewed` writes nothing for (DESIGN [227]).
#[case::past_the_floor_while_the_deadline_is_an_hour_away(Some(&[("zirbana.tools.local", 17_385, 50)][..]), "2026-11-24T09:00:00Z", None)]
fn traffic_renews_a_deadline_when_the_bytes_received_pass_the_floor(#[case] networks: Option<&[(&str, u64, u64)]>, #[case] now: Timestamp, #[case] want: Option<(&str, u64)>) -> Result<(), Failure> {
    let record = Record { deadline: "2026-11-24T10:00:00Z".parse()?, received: 1000 };
    let want = want.map(|(deadline, received)| deadline.parse().map(|deadline| Record { deadline, received })).transpose()?;
    let label = "2026-11-26T10:00:00Z".parse()?;
    assert_eq!(renewal(Some(&record), label, &summary("1h"), &stats(networks), now)?, want, "DESIGN [227], [228]: networks {networks:?}, now {now}");
    Ok(())
}

#[rstest]
// A first sweep records the label's deadline and the bytes its interface took as it came up, and renews nothing (DESIGN [228]).
#[case::bytes_of_an_interface_come_up(1432)]
#[case::bytes_past_any_floor(99_999)]
fn first_sweep_records_the_labels_deadline_and_renews_nothing(#[case] received: u64) -> Result<(), Failure> {
    let label: Timestamp = "2026-11-24T10:00:00Z".parse()?;
    let observed = renewal(None, label, &summary("1h"), &stats(Some(&[("zirbana.tools.local", received, 50)])), "2026-11-24T09:30:00Z".parse()?)?;
    assert_eq!(observed, Some(Record { deadline: label, received }), "DESIGN [228]: no deadline file, {received} bytes");
    Ok(())
}

#[test]
fn renewal_reads_its_time_from_the_label() -> Result<(), Failure> {
    let (record, label, now) = (Record { deadline: "2026-11-24T10:00:00Z".parse()?, received: 1000 }, "2026-11-26T10:00:00Z".parse()?, "2026-11-24T09:30:00Z".parse()?);
    let traffic = stats(Some(&[("zirbana.tools.local", 17_385, 50)]));
    // DESIGN [212], [227]: now plus the label's hour and a half.
    let want = Record { deadline: "2026-11-24T11:00:00Z".parse()?, received: 17_385 };
    assert_eq!(renewal(Some(&record), label, &summary("1h 30m"), &traffic, now)?, Some(want), "`zirbana.time` of `1h 30m`");
    assert_matches!(renewal(Some(&record), label, &summary("soon"), &traffic, now), Err(RenewalError::Jiff(_)), "`zirbana.time` of `soon`");
    assert_matches!(renewal(Some(&record), label, &summary("0s"), &traffic, now), Err(RenewalError::Time(Refusal::Value { .. })), "`zirbana.time` of `0s`, no time above zero");
    Ok(())
}

/// A sample that lacks the bytes one network received sets no baseline and renews nothing, and the bytes of every network sum to the top of the
/// counter at most (DESIGN [228]).
#[test]
fn renewal_reads_a_whole_sample_alone_and_its_sum_stops_at_the_counters_top() -> Result<(), Failure> {
    let (record, label, now) = (Record { deadline: "2026-11-24T10:00:00Z".parse()?, received: 1000 }, "2026-11-26T10:00:00Z".parse()?, "2026-11-24T09:30:00Z".parse()?);
    let mut partial = stats(Some(&[("zirbana.tools.local", 99_999, 50), ("bridge", 0, 0)]));
    partial.networks.iter_mut().flatten().filter(|(name, _)| *name == "bridge").for_each(|(_, network)| network.rx_bytes = None);
    assert_eq!(renewal(Some(&record), label, &summary("1h"), &partial, now)?, None, "a network that states no bytes received");
    assert_eq!(renewal(None, label, &summary("1h"), &partial, now)?, None, "a first sweep of a sample that states no bytes of one network");
    let mut silent = stats(Some(&[("zirbana.tools.local", 0, 0)]));
    silent.networks.iter_mut().flatten().for_each(|(_, network)| network.rx_bytes = None);
    assert_eq!(renewal(None, label, &summary("1h"), &silent, now)?, None, "a first sweep of a sample whose one network states no bytes");
    let full = stats(Some(&[("zirbana.tools.local", u64::MAX, 0), ("bridge", 1, 0)]));
    assert_eq!(renewal(None, label, &summary("1h"), &full, now)?, Some(Record { deadline: label, received: u64::MAX }), "two counters past the top");
    Ok(())
}

/// A container with no `zirbana.time` label is renewed by nothing, so no sweep records it, however many bytes it received.
#[test]
fn container_with_no_time_label_records_nothing() -> Result<(), Failure> {
    let (record, label, now) = (Record { deadline: "2026-11-24T10:00:00Z".parse()?, received: 1000 }, "2026-11-26T10:00:00Z".parse()?, "2026-11-24T09:30:00Z".parse()?);
    let container = ContainerSummary { labels: Some(HashMap::from([("zirbana.lifetime".to_owned(), "expiring".to_owned())])), ..ContainerSummary::default() };
    let traffic = stats(Some(&[("zirbana.tools.local", 99_999, 50)]));
    assert_eq!((renewal(None, label, &container, &traffic, now)?, renewal(Some(&record), label, &container, &traffic, now)?), (None, None), "DESIGN [228]");
    Ok(())
}

/// The deadline a renewal at an instant gives a held one, of a container renewed by `time` whose traffic is past the floor, or none.
fn renewed(deadline: Timestamp, now: Timestamp, time: Duration) -> Result<Option<Timestamp>, Failure> {
    let (record, traffic) = (Record { deadline, received: 0 }, stats(Some(&[("zirbana.tools.local", 16_385, 0)])));
    Ok(renewal(Some(&record), deadline, &summary(&Span::try_from(*time.as_ref())?.to_string()), &traffic, now)?.map(|record| record.deadline))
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
        let (now, time) = (later.checked_sub(span)?, Duration::try_from(Span::try_from(span)?)?);
        let want = (moved * 20 > nanoseconds).then_some(later);
        prop_assert_eq!(renewed(deadline, now, time)?, want, "deadline {}, now {}, time {}ns", deadline, now, nanoseconds);
        prop_assert_eq!(renewed(later, now, time)?, None, "a second renewal of {} at {} for {}ns", later, now, nanoseconds);
    }

}
