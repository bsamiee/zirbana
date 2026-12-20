use core::num::NonZero;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::sync::nonpoison::Mutex;

use nonempty_collections::NEVec;
use bollard_stubs::models::{ContainerCreateBody, HostConfig, Network, PortBinding};
use proptest::collection::vec;
use proptest::prelude::{Just, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use tokio::runtime::Builder;
use zirbana_deployment::execution::apply_containers;
use zirbana_docker::container::Wanted;
use zirbana_docker::rollout::{Change, ProjectObservation, Resource, Steps, planned};
use zirbana_document::host::Os;
use zirbana_image::acquisition::Image;

use super::{DIGEST, Failure, IMAGE, PROJECT, SEARCH, holding, labels, owned, row, search, tools, wanted_of};

#[derive(Debug, Clone, Copy)]
enum Kind {
    Unchanged,
    Made,
    Failing,
}

struct Walked {
    steps: Vec<(Step, Kind)>,
    outcome: Result<(), NEVec<Step>>,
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
        let marked = match change {
            Change::Unchanged { name } | Change::Remove { name, .. } => Some(name),
            Change::CreateNetwork(_)
            | Change::RemoveNetwork { name: _, id: _ }
            | Change::CreateVolume { name: _, body: _ }
            | Change::Create(_)
            | Change::Group(_)
            | Change::Recreate { .. }
            | Change::Start { .. }
            | Change::Probe { .. }
            | Change::Update { .. } => None,
        };
        match marked.as_ref().and_then(|name| walk.planned.get(name)) {
            None => Ok(()),
            Some(&(step, kind)) => {
                let open = walk.open.fetch_add(1, Ordering::SeqCst) + 1;
                walk.peak.fetch_max(open, Ordering::SeqCst);
                walk.stages.lock().push(step.stage);
                tokio::task::yield_now().await;
                walk.open.fetch_sub(1, Ordering::SeqCst);
                walk.stages.lock().push(step.stage);
                walk.ended.lock().push(step);
                match kind {
                    Kind::Failing => Err(NEVec::new(step)),
                    Kind::Unchanged | Kind::Made => Ok(()),
                }
            }
        }
    };
    let outcome = Builder::new_current_thread().build()?.block_on(apply_containers(async |_: Image| Ok::<(), NEVec<Step>>(()), contained, bound, Vec::new(), stepped));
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
        }).collect::<BTreeSet<_>>();
        let expected = if failures.is_empty() { Ok(()) } else { Err(failures) };
        prop_assert_eq!(
            (outcome.map_err(|refused| refused.into_iter().collect::<BTreeSet<_>>()), ended),
            (expected, carried.collect::<Vec<_>>()),
            "failures of the attempted changes and changes carried out, under a bound of {} over {:?}", bound, plan
        );
    }
}

#[rstest]
#[case::pull_fails(Some("registry refused candidate"))]
#[case::pull_succeeds(None)]
#[tokio::test]
async fn published_port_is_released_only_for_an_available_replacement(#[case] failure: Option<&'static str>) -> Result<(), Failure> {
    let old = "zirbana.tools.local.old-search";
    let sibling = "zirbana.tools.local.worker";
    let image = Image::from_reference(IMAGE, DIGEST);
    let target = search("", Os::Linux)?;
    let provision = Image::from_reference("docker.io/library/alpine:3.24", "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    let worker = wanted_of(&row("worker", "", Os::Linux)?, Os::Linux, &[], &BTreeMap::new())?;
    let worker = Wanted { body: ContainerCreateBody { image: Some(provision.name.clone()), ..worker.body }, image: provision.selector(), ..worker };
    let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some("49160".to_owned()) };
    let target = Wanted {
        body: ContainerCreateBody {
            host_config: Some(HostConfig { port_bindings: Some(HashMap::from([("7700/tcp".to_owned(), Some(vec![binding]))])), ..target.body.host_config.unwrap_or_default() }),
            ..target.body
        },
        ..target
    };
    let held = holding(&Wanted { name: old.to_owned(), ..target.clone() });
    let (departing, free) = ("search-retired-bridge", "unused-bridge");
    let observed = ProjectObservation {
        containers: vec![held],
        networks: [departing, free].into_iter().map(|name| Network {
            name: Some(name.to_owned()), id: Some(format!("id-{name}")), labels: Some(labels([("zirbana.project", PROJECT)])), ..Network::default()
        }).chain([owned()]).collect(),
        network_members: BTreeMap::from([(format!("id-{departing}"), BTreeSet::from([format!("id-{old}")])), (format!("id-{free}"), BTreeSet::new())]),
        ..ProjectObservation::default()
    };
    let steps = planned(&tools()?, &[target, worker], &[], &observed)?;
    let pulls = RefCell::new(Vec::new());
    let changes = RefCell::new(Vec::new());
    let outcome: Result<(), NEVec<&str>> = apply_containers(
        async |image: Image| {
            pulls.borrow_mut().push(image.name.clone());
            failure.filter(|_| image.name == IMAGE).map_or(Ok(()), |reason| Err(NEVec::new(reason)))
        },
        async |change: Change| {
            changes.borrow_mut().push((pulls.borrow().len(), change.resource()));
            Ok::<_, NEVec<&'static str>>(())
        },
        NonZero::<usize>::MIN,
        vec![image, provision],
        steps,
    ).await;
    let container = |name: &str| Resource::Container(name.to_owned());
    let network = |name: &str| Resource::Network(name.to_owned());
    let expected = match failure {
        Some(_) => vec![container(sibling), network(free)],
        None => vec![container(old), container(SEARCH), container(sibling), network(departing), network(free)],
    };
    assert_eq!(pulls.into_inner(), [IMAGE, "docker.io/library/alpine:3.24"]);
    assert_eq!((outcome, changes.into_inner()), (failure.map_or(Ok(()), |reason| Err(NEVec::new(reason))), expected.into_iter().map(|change| (2, change)).collect::<Vec<_>>()));
    Ok(())
}
