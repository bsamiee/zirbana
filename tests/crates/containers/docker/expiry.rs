use jiff::{SignedDuration, Timestamp};
use proptest::prelude::{Just, Strategy, prop_assert_eq, prop_oneof};
use proptest::{option, property_test};
use zirbana_docker::expiry::{Deadline, Lifetime};

// --- [FIXTURES] ------------------------------------------------------------------------

const NOW: Timestamp = Timestamp::constant(1_795_512_600, 0);

fn moments() -> impl Strategy<Value = Timestamp> { prop_oneof![Just(0), Just(-1), Just(1), -200_000_i64..200_000].prop_map(|seconds| NOW + SignedDuration::from_secs(seconds)) }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn new_connections_can_extend_a_deadline_but_never_shorten_it(
    #[strategy = option::of((moments(), 0_u64..4).prop_map(|(at, accepted)| Deadline { at, accepted }))] held: Option<Deadline>,
    #[strategy = moments()] labelled: Timestamp,
    #[strategy = 1_i64..100_000] seconds: i64,
    #[strategy = 0_u64..4] accepted: u64,
) {
    let time = SignedDuration::from_secs(seconds);
    let lifetime = Lifetime::new(time, true)?;
    let renewed = |record: Option<&Deadline>, sampled| lifetime.renewed(record, Some(labelled), sampled, NOW);
    let at = match &held {
        Some(held) if accepted != 0 && accepted != held.accepted => held.at.max(NOW + time),
        Some(held) => held.at,
        None if labelled < NOW => NOW + time,
        None => labelled,
    };
    let after = renewed(held.as_ref(), Some(accepted));
    prop_assert_eq!(&after, &Deadline { at, accepted });
    prop_assert_eq!(&renewed(Some(&after), Some(accepted)), &after, "a second look at the same count");
    prop_assert_eq!(renewed(Some(&after), None), after, "a container that cannot be sampled");
}
