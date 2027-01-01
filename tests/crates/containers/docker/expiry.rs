use core::error::Error;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse};
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::{Just, Strategy, prop_assert, prop_assert_eq, prop_oneof};
use proptest::{option, property_test};
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use zirbana_docker::containers::temporary::IMAGES;
use zirbana_docker::expiry::{Deadline, Deadlines, Lifetime};
use zirbana_docker::{ContainerSpec, Label, Namespace, Project, projects::Observation};
use zirbana_machine::Machine;

// --- [VALUES] --------------------------------------------------------------------------

const NOW: Timestamp = Timestamp::constant(1_795_512_600, 0);

// --- [FIXTURES] ------------------------------------------------------------------------

fn moments() -> impl Strategy<Value = Timestamp> { prop_oneof![Just(0), Just(-1), Just(1), -200_000_i64..200_000].prop_map(|seconds| NOW + SignedDuration::from_secs(seconds)) }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_new_connection_alone_moves_a_deadline_and_never_to_an_earlier_time(
    #[strategy = (moments(), 0_u64..4).prop_map(|(at, accepted)| Deadline { at, accepted })] held: Deadline,
    #[strategy = 1_i64..100_000] seconds: i64,
    #[strategy = option::of(0_u64..4)] accepted: Option<u64>,
) {
    let time = SignedDuration::from_secs(seconds);
    let lifetime = Lifetime { time, renews_on_activity: true };
    let next = lifetime.renewed(Some(&held), None, accepted, NOW);
    let connected = accepted.is_some_and(|accepted| accepted > 0 && accepted != held.accepted);
    prop_assert_eq!((next.at >= held.at, next.at > held.at), (true, connected && NOW + time > held.at), "{:?}", next);
    prop_assert!([held.at, NOW + time].contains(&next.at), "{:?}", next);
    prop_assert_eq!(lifetime.renewed(Some(&next), None, accepted, NOW + time), next, "a later look at the same count");
}

#[rstest]
#[case::as_it_was_created("web", None, None, None, false, 18)]
#[case::renewed_since("web", None, None, Some(30), false, 30)]
#[case::shortened_since("web", None, None, Some(5), false, 5)]
#[case::unreadable("web", None, Some("soon"), None, false, 48)]
#[case::of_another_lifetime("web", None, None, Some(30), true, 48)]
#[case::of_another_container("api", None, None, Some(30), false, 48)]
#[case::of_the_container_under_its_former_name("api", Some("api"), None, Some(30), false, 30)]
#[tokio::test]
async fn a_new_version_inherits_the_deadline(
    #[case] former: &str,
    #[case] replaces: Option<&str>,
    #[case] label: Option<&str>,
    #[case] recorded: Option<i64>,
    #[case] renews: bool,
    #[case] want: i64,
) -> Result<(), Box<dyn Error>> {
    let (project, folder, time) = (Project::new(Namespace::new("expiry"), "shop"), TempDir::new()?, SignedDuration::from_hours(48));
    let at = |hours| NOW + SignedDuration::from_hours(hours);
    let service = |name| ContainerSpec::service(&project, name, IMAGES.curl.clone(), &[], ContainerCreateBody::default());
    let created = service(former).expiring(&project.namespace, Lifetime { time, renews_on_activity: false }, at(18));
    let key = project.namespace.key(Label::Deadline);
    let mut labels = created.labels(&project)?;
    labels.extend(label.map(|text| (key.clone(), text.to_owned())));
    let held = json!({ "Id": "held", "Name": created.name, "State": { "Status": "running" }, "Config": { "Labels": labels } });
    let observed = Observation { containers: vec![serde_path_to_error::deserialize::<_, ContainerInspectResponse>(held)?.try_into()?], project: project.clone(), .. };
    recorded.map_or(Ok(()), |hours| fs_err::write(folder.path().join("held"), json!({ "at": at(hours), "accepted": 0 }).to_string()))?;
    let deadlines = Deadlines::read(&Machine::LOCAL, folder.path(), &observed, [("web".to_owned(), Lifetime { time, renews_on_activity: renews })].into()).await?;
    let next = ContainerSpec { replaces: replaces.map(|name| project.container_name(name)), ..service("web") };
    let deadline = deadlines.limit(next, NOW).labels(&project)?.get(&key).map(|deadline| deadline.parse::<Timestamp>()).transpose()?;
    assert_eq!(deadline, Some(at(want)));
    Ok(())
}
