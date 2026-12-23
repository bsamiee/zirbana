use core::cell::RefCell;
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::sync::nonpoison::Mutex;

use bollard::models::{ContainerInspectResponse, Network, PortBinding};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use proptest::collection::vec;
use proptest::prelude::{Just, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use serde_json::json;
use tokio::runtime::Builder;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Plan};
use zirbana_docker::{ContainerSpec, ImageReference};
use zirbana_placement::resources::Os;
use zirbana_registry::PinnedImage;

use super::{Failure, IMAGE, PROJECT, SEARCH, owned, pinned, row, search, spec_of, tools};

#[derive(Debug, Clone, Copy)]
enum Kind {
    Unchanged,
    Made,
    Failing,
}

struct Walked {
    steps: Vec<(Step, Kind)>,
    outcome: Result<(), NEVec<FixtureFailure<Step>>>,
    ended: Vec<Step>,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Step {
    stage: usize,
    change: usize,
}

#[derive(Debug, PartialEq)]
enum FixtureFailure<T> {
    Failed(T),
    Missing(String),
    Unexpected(Box<Change>),
}

struct Walk {
    planned: BTreeMap<String, (Step, Kind)>,
    ended: Mutex<Vec<Step>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn walked(bound: NonZero<usize>, plan: &[Vec<Kind>]) -> Result<Walked, io::Error> {
    let named = |Step { stage, change }: Step| format!("{stage}.{change}");
    let steps = plan.iter().enumerate().flat_map(|(stage, kinds)| kinds.iter().enumerate().map(move |(change, &kind)| (Step { stage, change }, kind)));
    let steps = steps.collect::<Vec<_>>();
    let planned = steps.iter().map(|&(step, kind)| (named(step), (step, kind))).collect::<BTreeMap<_, _>>();
    let mut built = plan.iter().enumerate().map(|(stage, kinds)| {
        let stage_changes = kinds.iter().enumerate().map(move |(change, kind)| match kind {
            Kind::Unchanged => Change::Unchanged { name: named(Step { stage, change }) },
            Kind::Made | Kind::Failing => Change::Remove { name: named(Step { stage, change }), id: named(Step { stage, change }) },
        });
        stage_changes.collect::<Vec<_>>()
    });
    let changes = Plan { create: built.next().unwrap_or_default(), remove: built.next_back().unwrap_or_default(), levels: built.collect(), ..Plan::default() };
    let walk = Walk { planned, ended: Mutex::new(Vec::new()) };
    let contained = async |change| {
        let name = match change {
            Change::Unchanged { name } | Change::Remove { name, .. } => name,
            unexpected => return Err(NEVec::new(FixtureFailure::Unexpected(Box::new(unexpected)))),
        };
        let &(step, kind) = walk.planned.get(&name).ok_or_else(|| NEVec::new(FixtureFailure::Missing(name)))?;
        tokio::task::yield_now().await;
        walk.ended.lock().push(step);
        match kind {
            Kind::Failing => Err(NEVec::new(FixtureFailure::Failed(step))),
            Kind::Unchanged | Kind::Made => Ok(()),
        }
    };
    let outcome = Builder::new_current_thread().build()?.block_on(changes.execute(Vec::new(), async |_: PinnedImage| Ok::<(), NEVec<FixtureFailure<Step>>>(()), contained, bound));
    let mut ended = walk.ended.into_inner();
    ended.sort_unstable();
    Ok(Walked { steps, outcome, ended })
}

proptest! {
    #[test]
    fn independent_changes_finish_and_unknown_cleanup_waits_after_a_failure(
        extra in 0_usize..4,
        plan in vec(vec(prop_oneof![3 => Just(Kind::Made), 1 => Just(Kind::Unchanged), 1 => Just(Kind::Failing)], 0..5), 2..6),
    ) {
        let bound = NonZero::<usize>::MIN.saturating_add(extra);
        let Walked { steps, outcome, ended } = walked(bound, &plan)?;
        let cleanup = plan.len().saturating_sub(1);
        let earlier_failure = steps.iter().any(|(step, kind)| step.stage < cleanup && matches!(kind, Kind::Failing));
        let ran = steps.iter().filter(|(step, _)| step.stage < cleanup || !earlier_failure);
        let carried = ran.clone().filter_map(|(step, kind)| match kind {
            Kind::Made | Kind::Failing => Some(*step),
            Kind::Unchanged => None,
        });
        let failures = ran.filter_map(|(step, kind)| match kind {
            Kind::Failing => Some(*step),
            Kind::Made | Kind::Unchanged => None,
        }).collect::<Vec<_>>();
        let (mut recorded, invalid): (Vec<_>, Vec<_>) = outcome.err().into_iter().flatten().partition_map(|failure| match failure {
            FixtureFailure::Failed(step) => Either::Left(step),
            other => Either::Right(other),
        });
        recorded.sort_unstable();
        prop_assert_eq!(
            (invalid, recorded, ended),
            (Vec::new(), failures, carried.collect::<Vec<_>>()),
            "unexpected errors, failures of the attempted changes, and changes carried out, under a bound of {} over {:?}", bound, plan
        );
    }
}

#[rstest]
#[case::pull_fails(Some("registry refused candidate"), None, None, &["registry refused candidate"])]
#[case::release_and_sibling_fail(None, Some("could not retire predecessor"), Some("worker could not start"), &["could not retire predecessor", "worker could not start"])]
#[case::pull_succeeds(None, None, None, &[])]
#[tokio::test]
async fn a_replacement_waits_for_its_image_and_the_release_of_its_port(
    #[case] pull_failure: Option<&'static str>,
    #[case] release_failure: Option<&'static str>,
    #[case] worker_failure: Option<&'static str>,
    #[case] failures: &[&str],
) -> Result<(), Failure> {
    let old = "zirbana.tools.local.old-search";
    let old_id = "137093b4cf69";
    let datagrams = "zirbana.tools.local.old-datagrams";
    let datagrams_id = "8430a0d7bc7e";
    let sibling = "zirbana.tools.local.worker";
    let image = pinned(IMAGE)?;
    let mut target = search("", Os::Linux)?;
    let provision = pinned("docker.io/library/alpine:3.24@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")?;
    let project = tools()?;
    let worker = ContainerSpec { image: ImageReference::from(&provision), ..spec_of(&row("worker", "", Os::Linux)?, Os::Linux, &[], &BTreeMap::new())? };
    let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some("49160".to_owned()) };
    target.body.host_config.get_or_insert_default().port_bindings = Some(HashMap::from([("7700/tcp".to_owned(), Some(vec![binding]))]));
    let held = serde_path_to_error::deserialize::<_, Vec<ContainerInspectResponse>>(json!([{
        "Id": old_id,
        "Name": format!("/{old}"),
        "State": {"Running":true},
        "Config": {"Labels": {"zirbana.project": PROJECT}},
        "HostConfig": {"PortBindings": {"9900/tcp":[{"HostIp":"","HostPort":""}]}},
        "NetworkSettings": {"Ports": {"9900/tcp":[{"HostIp":"0.0.0.0","HostPort":"49160"}]}}
    }, {
        "Id": datagrams_id,
        "Name": format!("/{datagrams}"),
        "State": {"Running":true},
        "Config": {"Labels": {"zirbana.project": PROJECT}},
        "HostConfig": {"PortBindings": {"9900/udp":[{"HostIp":"","HostPort":""}]}},
        "NetworkSettings": {"Ports": {"9900/udp":[{"HostIp":"0.0.0.0","HostPort":"49160"}]}}
    }]))?;
    let (departing, free) = ("search-retired-bridge", "unused-bridge");
    let observed = Observation {
        containers: held,
        networks: [departing, free].into_iter().map(|name| Network { name: Some(name.to_owned()), id: Some(format!("id-{name}")), ..owned() }).chain([owned()]).collect(),
        network_members: BTreeMap::from([(format!("id-{departing}"), BTreeSet::from([old_id.to_owned()])), (format!("id-{free}"), BTreeSet::from([datagrams_id.to_owned()]))]),
        ..Observation::default()
    };
    let plan = Plan::new(&project, &[target, worker], &[], &observed)?;
    let images = plan.images([&image, &provision])?;
    let pulls = RefCell::new(Vec::new());
    let changes = RefCell::new(Vec::new());
    let outcome: Result<(), NEVec<FixtureFailure<&str>>> = plan
        .execute(
            images,
            async |pulled: PinnedImage| {
                pulls.borrow_mut().push((pulled.reference.clone(), pulled.digest.to_string()));
                pull_failure.filter(|_| pulled.reference == IMAGE).map_or(Ok(()), |reason| Err(NEVec::new(FixtureFailure::Failed(reason))))
            },
            async |change: Change| {
                let (operation, name, subject) = match change {
                    Change::Remove { name, id } => ("remove", name, id),
                    Change::Create(spec) => ("create", spec.name, spec.image.name),
                    Change::RemoveNetwork { name, id } => ("remove bridge", name, id),
                    unexpected => return Err(NEVec::new(FixtureFailure::Unexpected(Box::new(unexpected)))),
                };
                let failure = match (operation, name.as_str(), subject.as_str()) {
                    ("remove", _, id) if id == old_id => release_failure,
                    ("create", name, _) if name == sibling => worker_failure,
                    _ => None,
                };
                changes.borrow_mut().push((pulls.borrow().len(), operation, name, subject));
                failure.map_or(Ok(()), |reason| Err(NEVec::new(FixtureFailure::Failed(reason))))
            },
            NonZero::<usize>::MIN,
        )
        .await;
    let retire = pull_failure.is_none().then_some(("remove", old, old_id));
    let promoted = (pull_failure.is_none() && release_failure.is_none()).then_some((("create", SEARCH, IMAGE), ("remove bridge", departing, "id-search-retired-bridge")));
    let expected = iter::once(("remove", datagrams, datagrams_id))
        .chain(retire)
        .chain(promoted.map(|(create, _)| create))
        .chain([("create", sibling, provision.reference.as_str())])
        .chain(promoted.map(|(_, clear)| clear))
        .chain([("remove bridge", free, "id-unused-bridge")]);
    let mut pulls = pulls.into_inner();
    pulls.sort_unstable();
    assert_eq!(pulls, [(&provision.reference, &provision.digest), (&image.reference, &image.digest)].map(|(name, digest)| (name.clone(), digest.to_string())));
    assert_eq!(outcome.err().map_or_default(Vec::from), failures.iter().copied().map(FixtureFailure::Failed).collect::<Vec<_>>());
    assert_eq!(changes.into_inner(), expected.into_iter().map(|(action, name, subject)| (2, action, name.to_owned(), subject.to_owned())).collect::<Vec<_>>());
    Ok(())
}
