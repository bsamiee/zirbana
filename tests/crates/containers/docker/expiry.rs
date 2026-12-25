use bollard::models::ContainerSummary;
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::{Just, Strategy, prop_assert_eq, prop_oneof};
use proptest::{option, property_test};
use zirbana_docker::expiry::{Deadline, Lifetime};
use zirbana_docker::{Namespace, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const NAMESPACE: Namespace = Namespace::new("expiry");
const NOW: Timestamp = Timestamp::constant(1_795_512_600, 0);

fn moments() -> impl Strategy<Value = Timestamp> { prop_oneof![Just(0), Just(-1), Just(1), -200_000_i64..200_000].prop_map(|seconds| NOW + SignedDuration::from_secs(seconds)) }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_deadline_moves_only_for_new_connections_and_never_to_an_earlier_time(
    #[strategy = option::of((moments(), 0_u64..4).prop_map(|(at, accepted)| Deadline { at, accepted, .. }))] held: Option<Deadline>,
    #[strategy = moments()] labelled: Timestamp,
    #[strategy = 1_i64..100_000] seconds: i64,
    #[strategy = 0_u64..4] accepted: u64,
) {
    let time = SignedDuration::from_secs(seconds);
    let labels = Lifetime::new(time, true)?.labels(&Project::new(NAMESPACE, "shop"), "web", labelled);
    let container = ContainerSummary { labels: Some(labels), ..ContainerSummary::default() };
    let renewed = |record: Option<&Deadline>, sampled| Deadline::renewed(record, &NAMESPACE, &container, sampled, NOW);
    let at = match &held {
        Some(held) if accepted > held.accepted => held.at.max(NOW + time),
        Some(held) => held.at,
        None if labelled < NOW => NOW + time,
        None => labelled,
    };
    let after = renewed(held.as_ref(), Some(accepted))?.or_else(|| held.clone());
    prop_assert_eq!(&after, &Some(Deadline { at, accepted, .. }));
    prop_assert_eq!(renewed(after.as_ref(), Some(accepted))?, None, "a second look at the same count");
    prop_assert_eq!(renewed(held.as_ref(), None)?, None, "a container that cannot be sampled");
}
