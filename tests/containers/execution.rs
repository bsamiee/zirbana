use core::cell::RefCell;
use core::iter;
use core::num::NonZero;
use core::sync::atomic::{AtomicUsize, Ordering};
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
use zirbana::host::Os;
use zirbana_build::acquisition::{Image, select_acquisitions};
use zirbana_docker::container::wanted;
use zirbana_docker::endpoint::Gateway;
use zirbana_docker::rollout::{Change, ProjectObservation, Steps, planned};

use super::{BRIDGE, DIGEST, Failure, IMAGE, NOW, PROJECT, SEARCH, owned, row, search, tools};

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
    stages: Vec<usize>,
    peak: usize,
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
    open: AtomicUsize,
    peak: AtomicUsize,
    stages: Mutex<Vec<usize>>,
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
    let stepped = Steps { prepared: built.next().unwrap_or_default(), cleared: built.next_back().unwrap_or_default(), waves: built.collect(), ..Steps::default() };
    let walk = Walk { planned, open: AtomicUsize::new(0), peak: AtomicUsize::new(0), stages: Mutex::new(Vec::new()), ended: Mutex::new(Vec::new()) };
    let contained = async |change| {
        let name = match change {
            Change::Unchanged { name } | Change::Remove { name, .. } => name,
            unexpected => return Err(NEVec::new(FixtureFailure::Unexpected(Box::new(unexpected)))),
        };
        let &(step, kind) = walk.planned.get(&name).ok_or_else(|| NEVec::new(FixtureFailure::Missing(name)))?;
        let open = walk.open.fetch_add(1, Ordering::SeqCst) + 1;
        walk.peak.fetch_max(open, Ordering::SeqCst);
        walk.stages.lock().push(step.stage);
        tokio::task::yield_now().await;
        walk.open.fetch_sub(1, Ordering::SeqCst);
        walk.stages.lock().push(step.stage);
        walk.ended.lock().push(step);
        match kind {
            Kind::Failing => Err(NEVec::new(FixtureFailure::Failed(step))),
            Kind::Unchanged | Kind::Made => Ok(()),
        }
    };
    let outcome = Builder::new_current_thread().build()?.block_on(stepped.apply(async |_: Image| Ok::<(), NEVec<FixtureFailure<Step>>>(()), contained, bound, Vec::new(), Image::selector));
    let Walk { planned: _, open: _, peak, stages, ended } = walk;
    let mut ended = ended.into_inner();
    ended.sort_unstable();
    Ok(Walked { steps, outcome, ended, stages: stages.into_inner(), peak: peak.into_inner() })
}

proptest! {
    #[test]
    fn stages_run_in_turn_each_with_its_changes_at_once_up_to_the_bound(
        extra in 0_usize..4,
        plan in vec(vec(prop_oneof![Just(Kind::Unchanged), Just(Kind::Made)], 0..5), 2..6),
    ) {
        let bound = NonZero::<usize>::MIN.saturating_add(extra);
        let Walked { steps, outcome, ended, stages, peak } = walked(bound, &plan)?;
        let made = steps.into_iter().filter_map(|(step, kind)| match kind {
            Kind::Made | Kind::Failing => Some(step),
            Kind::Unchanged => None,
        });
        let made = made.collect::<Vec<_>>();
        let widest = made.chunk_by(|before, after| before.stage == after.stage).map(<[Step]>::len).max().unwrap_or(0);
        prop_assert_eq!(
            (outcome, ended, peak, stages.is_sorted()),
            (Ok(()), made, bound.get().min(widest), true),
            "outcome, changes carried out, most at once, and stages in turn, under a bound of {} over {:?}", bound, plan
        );
    }

    #[test]
    fn independent_changes_finish_and_unknown_cleanup_waits_after_a_failure(
        extra in 0_usize..4,
        plan in vec(vec(prop_oneof![3 => Just(Kind::Made), 1 => Just(Kind::Unchanged), 1 => Just(Kind::Failing)], 0..5), 2..6),
    ) {
        let bound = NonZero::<usize>::MIN.saturating_add(extra);
        let Walked { steps, outcome, ended, stages: _, peak: _ } = walked(bound, &plan)?;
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
    let image = Image::from_reference(IMAGE, DIGEST);
    let mut target = search("", Os::Linux)?;
    let provision = Image::from_reference("docker.io/library/alpine:3.24", "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    let project = tools()?;
    let worker = wanted(&project, &row("worker", "", Os::Linux)?, Gateway::Bridge(BRIDGE.into()), &provision.selector(), NOW, &[], &BTreeMap::new())?;
    let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some("49160".to_owned()) };
    target.configure(|body| body.host_config.get_or_insert_default().port_bindings = Some(HashMap::from([("7700/tcp".to_owned(), Some(vec![binding]))])))?;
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
    let observed = ProjectObservation {
        containers: held,
        networks: [departing, free].into_iter().map(|name| Network { name: Some(name.to_owned()), id: Some(format!("id-{name}")), ..owned() }).chain([owned()]).collect(),
        network_members: BTreeMap::from([(format!("id-{departing}"), BTreeSet::from([old_id.to_owned()])), (format!("id-{free}"), BTreeSet::from([datagrams_id.to_owned()]))]),
        ..ProjectObservation::default()
    };
    let steps = planned(&project, &[target, worker], &[], &observed)?;
    let acquisitions = select_acquisitions(&steps, [&image, &provision]);
    let pulls = RefCell::new(Vec::new());
    let changes = RefCell::new(Vec::new());
    let outcome: Result<(), NEVec<FixtureFailure<&str>>> = steps
        .apply(
            async |pulled: Image| {
                pulls.borrow_mut().push((pulled.name.clone(), pulled.digest.to_string()));
                pull_failure.filter(|_| pulled.name == IMAGE).map_or(Ok(()), |reason| Err(NEVec::new(FixtureFailure::Failed(reason))))
            },
            async |change: Change| {
                let (operation, name, subject) = match change {
                    Change::Remove { name, id } => ("remove", name, id),
                    Change::Create(wanted) => ("create", wanted.name, wanted.image.name),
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
            acquisitions,
            Image::selector,
        )
        .await;
    let retire = pull_failure.is_none().then_some(("remove", old, old_id));
    let promoted = (pull_failure.is_none() && release_failure.is_none()).then_some((("create", SEARCH, IMAGE), ("remove bridge", departing, "id-search-retired-bridge")));
    let expected = iter::once(("remove", datagrams, datagrams_id))
        .chain(retire)
        .chain(promoted.map(|(create, _)| create))
        .chain([("create", sibling, provision.name.as_str())])
        .chain(promoted.map(|(_, clear)| clear))
        .chain([("remove bridge", free, "id-unused-bridge")]);
    let mut pulls = pulls.into_inner();
    pulls.sort_unstable();
    assert_eq!(pulls, [(&provision.name, &provision.digest), (&image.name, &image.digest)].map(|(name, digest)| (name.clone(), digest.to_string())));
    assert_eq!(outcome.err().map_or_default(Vec::from), failures.iter().copied().map(FixtureFailure::Failed).collect::<Vec<_>>());
    assert_eq!(changes.into_inner(), expected.into_iter().map(|(action, name, subject)| (2, action, name.to_owned(), subject.to_owned())).collect::<Vec<_>>());
    Ok(())
}
