use bollard::models::ContainerSummary;
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::{Just, Strategy, prop_assert, prop_assert_eq, prop_oneof};
use proptest::property_test;
use zirbana_docker::expiry::{Deadline, Lifetime};
use zirbana_docker::{Label, Namespace, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const NAMESPACE: Namespace = Namespace::new("expiry");
const NOW: Timestamp = Timestamp::constant(1_795_512_600, 0);

fn moments() -> impl Strategy<Value = Timestamp> { prop_oneof![Just(0), Just(-1), Just(1), -200_000_i64..200_000].prop_map(|seconds| NOW + SignedDuration::from_secs(seconds)) }

fn records() -> impl Strategy<Value = Option<Deadline>> { proptest::option::of((moments(), 0_u64..4).prop_map(|(at, accepted)| Deadline { at, accepted, .. })) }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_deadline_moves_only_for_new_connections_and_never_to_an_earlier_time(
    #[strategy = records()] held: Option<Deadline>,
    #[strategy = moments()] labelled: Timestamp,
    #[strategy = 1_i64..100_000] seconds: i64,
    #[strategy = 0_u64..4] accepted: u64,
) {
    let time = SignedDuration::from_secs(seconds);
    let container = ContainerSummary { labels: Some(Lifetime::new(time, true)?.labels(&Project::new(NAMESPACE, "shop"), "web", labelled)), ..ContainerSummary::default() };
    let next = Deadline::renewed(held.as_ref(), &NAMESPACE, &container, Some(accepted), NOW)?;
    let after = next.or_else(|| held.clone()).ok_or_else(|| std::io::Error::other("the first look at a container records nothing"))?;
    prop_assert_eq!(after.accepted, accepted, "the record counts the connections seen");
    match &held {
        Some(held) if accepted > held.accepted => prop_assert_eq!(after.at, held.at.max(NOW + time)),
        Some(held) => prop_assert_eq!(after.at, held.at),
        None => prop_assert!(after.at >= NOW && (after.at == labelled || labelled < NOW && after.at == NOW + time), "{:?} for a label of {}", after, labelled),
    }
    prop_assert_eq!(Deadline::renewed(Some(&after), &NAMESPACE, &container, Some(accepted), NOW)?, None, "a second look at the same count");
    prop_assert_eq!(Deadline::renewed(held.as_ref(), &NAMESPACE, &container, None, NOW)?, None, "a container that cannot be sampled");
    prop_assert!(container.labels.is_some_and(|labels| labels.contains_key(&NAMESPACE.key(Label::Renew))));
}
