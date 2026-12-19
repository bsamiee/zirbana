use core::num::NonZero;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::nonpoison::Mutex;

use nonempty_collections::NEVec;
use oci_spec::OciSpecError;
use oci_spec::image::Digest;
use proptest::collection::vec;
use proptest::prelude::{Just, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use tokio::runtime::Builder;
use zirbana_deployment::{Drivers, applied, carried, guested};
use zirbana_docker::{Change, Guest, Steps};
use zirbana_document::Scope;
use zirbana_image::{Image, ImageSource};
use zirbana_supervisor::{Act, Install};

#[derive(Debug, Clone, Copy)]
enum Kind {
    Unchanged,
    Made,
    Failing,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const TIMER: &str = "zirbana.tend.43e915c1557a";

const SYSTEM_TIMER: &str = "zirbana.tend.44fc6530d01d";

const IMAGE: &str = "postgres";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum Mark {
    Copied(String, Scope),
    Supervised(String),
    Acquired(String),
    Contained(Box<Change>),
    Guest(Guest),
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

#[derive(Debug, PartialEq, Eq)]
struct Failed {
    call: usize,
}

// --- [SERVICES] ------------------------------------------------------------------------

struct Marked {
    marks: Mutex<Vec<Mark>>,
    failing: Option<usize>,
}

impl Marked {
    async fn marked(&self, mark: Mark) -> Result<(), Failed> {
        tokio::task::yield_now().await;
        let mut marks = self.marks.lock();
        let call = marks.len();
        marks.push(mark);
        if self.failing == Some(call) { Err(Failed { call }) } else { Ok(()) }
    }
}

impl Drivers for Marked {
    type Docker = Self;
    type Error = NEVec<Failed>;
    type Fault = Failed;

    async fn guest(&self, guest: &Guest) -> Result<(), NEVec<Failed>> { self.marked(Mark::Guest(guest.clone())).await.map_err(NEVec::new) }

    async fn copied(&self, version: &str, scope: Scope) -> Result<(), NEVec<Failed>> { self.marked(Mark::Copied(version.to_owned(), scope)).await.map_err(NEVec::new) }

    async fn supervised(&self, change: &zirbana_supervisor::Change) -> Result<(), Failed> { self.marked(Mark::Supervised(change.name.clone())).await }

    async fn acquired(docker: &Self, image: Image) -> Result<(), NEVec<Failed>> { docker.marked(Mark::Acquired(image.name)).await.map_err(NEVec::new) }

    async fn contained(docker: &Self, change: Change) -> Result<(), NEVec<Failed>> { docker.marked(Mark::Contained(Box::new(change))).await.map_err(NEVec::new) }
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
    let outcome = Builder::new_current_thread().build()?.block_on(applied(async |_: Image| Ok::<(), NEVec<Step>>(()), contained, bound, Vec::new(), stepped));
    let Walk { planned: _, open: _, peak, stages, ended } = walk;
    let mut ended = ended.into_inner();
    ended.sort_unstable();
    Ok(Walked { steps, outcome, ended, stages: stages.into_inner(), peak: peak.into_inner() })
}

const fn removed() -> Act { Act::Remove(BTreeSet::new()) }

fn job(name: &str, act: Act) -> zirbana_supervisor::Change { zirbana_supervisor::Change { name: name.to_owned(), scope: Scope::User, act, upload: None, ready: None } }

fn install(scope: Scope, timer: &str, differs: bool, act: Act) -> Install {
    Install { version: "1.4.2".to_owned(), differs, timer: zirbana_supervisor::Change { name: timer.to_owned(), scope, act, upload: None, ready: None } }
}

// --- [ORDER]

#[rstest]
#[case::agent_of_a_login_start(Some(job("zirbana.lima", removed())), vec![Mark::Supervised("zirbana.lima".to_owned()), Mark::Guest(Guest::Make)])]
#[case::no_agent(None, vec![Mark::Guest(Guest::Make)])]
#[tokio::test]
async fn guest_takes_its_step_after_its_agent_is_booted_out(#[case] agent: Option<zirbana_supervisor::Change>, #[case] want: Vec<Mark>) {
    let drivers = Marked { marks: Mutex::new(Vec::new()), failing: None };
    let outcome = guested(&drivers, agent.as_ref(), &Guest::Make).await;
    assert_eq!((outcome, drivers.marks.into_inner()), (Ok(()), want), "agent {agent:?}");
}

#[rstest]
#[case::copy_and_timer_changed(vec![install(Scope::User, TIMER, true, Act::Load(BTreeMap::new()))], None, vec![
    Mark::Copied("1.4.2".to_owned(), Scope::User),
    Mark::Supervised(TIMER.to_owned()),
    Mark::Acquired(IMAGE.to_owned()),
    Mark::Contained(Box::new(Change::Remove { name: "orphan".to_owned(), id: "orphan".to_owned() })),
    Mark::Contained(Box::new(Change::Remove { name: "search".to_owned(), id: "search".to_owned() })),
    Mark::Supervised("db".to_owned()),
    Mark::Supervised("cron".to_owned()),
    Mark::Supervised("web".to_owned()),
])]
#[case::system_copy_and_timer_after_the_user_s(
    vec![install(Scope::User, TIMER, false, Act::Unchanged), install(Scope::System, SYSTEM_TIMER, true, Act::Load(BTreeMap::new()))],
    None,
    vec![
        Mark::Copied("1.4.2".to_owned(), Scope::System),
        Mark::Supervised(SYSTEM_TIMER.to_owned()),
        Mark::Acquired(IMAGE.to_owned()),
        Mark::Contained(Box::new(Change::Remove { name: "orphan".to_owned(), id: "orphan".to_owned() })),
        Mark::Contained(Box::new(Change::Remove { name: "search".to_owned(), id: "search".to_owned() })),
        Mark::Supervised("db".to_owned()),
        Mark::Supervised("cron".to_owned()),
        Mark::Supervised("web".to_owned()),
    ]
)]
#[case::copy_and_timer_held(vec![install(Scope::User, TIMER, false, Act::Unchanged)], None, vec![
    Mark::Acquired(IMAGE.to_owned()),
    Mark::Contained(Box::new(Change::Remove { name: "orphan".to_owned(), id: "orphan".to_owned() })),
    Mark::Contained(Box::new(Change::Remove { name: "search".to_owned(), id: "search".to_owned() })),
    Mark::Supervised("db".to_owned()),
    Mark::Supervised("cron".to_owned()),
    Mark::Supervised("web".to_owned()),
])]
#[case::failed_acquisition_leaves_independent_changes(vec![install(Scope::User, TIMER, false, Act::Unchanged)], Some(0), vec![
    Mark::Acquired(IMAGE.to_owned()),
    Mark::Contained(Box::new(Change::Remove { name: "orphan".to_owned(), id: "orphan".to_owned() })),
    Mark::Contained(Box::new(Change::Remove { name: "search".to_owned(), id: "search".to_owned() })),
    Mark::Supervised("db".to_owned()),
    Mark::Supervised("cron".to_owned()),
    Mark::Supervised("web".to_owned()),
])]
#[case::container_failing(vec![install(Scope::User, TIMER, false, Act::Unchanged)], Some(1), vec![
    Mark::Acquired(IMAGE.to_owned()),
    Mark::Contained(Box::new(Change::Remove { name: "orphan".to_owned(), id: "orphan".to_owned() })),
    Mark::Contained(Box::new(Change::Remove { name: "search".to_owned(), id: "search".to_owned() })),
    Mark::Supervised("db".to_owned()),
    Mark::Supervised("cron".to_owned()),
    Mark::Supervised("web".to_owned()),
])]
#[case::daemon_failing_ends_after_its_stage(vec![install(Scope::User, TIMER, false, Act::Unchanged)], Some(3), vec![
    Mark::Acquired(IMAGE.to_owned()),
    Mark::Contained(Box::new(Change::Remove { name: "orphan".to_owned(), id: "orphan".to_owned() })),
    Mark::Contained(Box::new(Change::Remove { name: "search".to_owned(), id: "search".to_owned() })),
    Mark::Supervised("db".to_owned()),
    Mark::Supervised("cron".to_owned()),
])]
#[tokio::test]
async fn local_plan_carries_each_copy_and_timer_then_its_images_its_containers_and_its_daemons_in_turn_skipping_each_unchanged(
    #[case] install: Vec<Install>,
    #[case] failing: Option<usize>,
    #[case] want: Vec<Mark>,
) -> Result<(), OciSpecError> {
    let drivers = Marked { marks: Mutex::new(Vec::new()), failing };
    let scopes = install.iter().map(|held| (held.timer.scope, held.differs)).collect::<Vec<_>>();
    let (orphan, cache, search) =
        (Change::Remove { name: "orphan".to_owned(), id: "orphan".to_owned() }, Change::Unchanged { name: "cache".to_owned() }, Change::Remove { name: "search".to_owned(), id: "search".to_owned() });
    let steps = Steps { prepared: vec![orphan], waves: vec![vec![cache], vec![search]], ..Steps::default() };
    let reference = format!("docker.io/library/{IMAGE}:18");
    let image = Image { name: IMAGE.to_owned(), digest: "sha256:1111111111111111111111111111111111111111111111111111111111111111".parse::<Digest>()?, source: ImageSource { reference, signer: None } };
    let daemons = [vec![job("db", removed()), job("cron", removed())], vec![job("api", Act::Unchanged), job("web", Act::Load(BTreeMap::new()))]];
    let outcome = carried(&drivers, const { NonZero::new(2).unwrap() }, install, Some((&drivers, vec![image], steps)), &daemons).await;
    let failed = failing.map_or(Ok(()), |call| Err(NEVec::new(Failed { call })));
    let marks = drivers.marks.into_inner();
    assert_eq!((outcome, marks), (failed, want), "installs by scope and whether each copy differs: {scopes:?}, failing call: {failing:?}");
    Ok(())
}

// --- [PROPERTIES]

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
