use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::ErrorKind;

use futures::FutureExt;
use k8s_openapi::api::core::v1::{Pod, Secret};
use kube::ResourceExt;
use kube::api::{DeleteParams, Patch, PatchParams};
use kube::runtime::wait::conditions;
use nonempty_collections::nev;
use rstest::rstest;
use serde_json::json;
use tokio::time::Instant;
use zirbana_kubernetes::program::{File, Login, Program};
use zirbana_kubernetes::sessions::Limits;
use zirbana_kubernetes::tasks::{Attempt, Dispatch, ExitCause, Outcome, Progress, Task};
use zirbana_kubernetes::{KubernetesError, Namespace, Obstacle};
use zirbana_kubernetes_tests::{SharedCluster, before_first_change, deadline, project, wait_for, wait_ready};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const NAME: &str = "migrate";

pub(super) const WAITS_FOR_WORD: &str = "echo ran; until [ -e /tmp/word ]; do sleep 0.1; done";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Removal {
    Deletion,
    Purge,
    Replacement,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn prepare(namespace: &Namespace, program: &Program) -> Result<Task, KubernetesError> { namespace.prepare_task(NAME, program.workload(NAME, &BTreeMap::new())).await }

pub(super) async fn supervise(task: &Task, limit: Option<Duration>, dispatch: Dispatch) -> Result<Outcome, Box<dyn Error + Send + Sync>> {
    task.supervise(deadline(), limit, async || Ok(dispatch)).await
}

pub(super) fn ended(outcome: Outcome) -> Result<(u32, Option<ExitCause>), Outcome> {
    match outcome {
        Outcome::Exited(exit) => Ok((exit.status, exit.cause)),
        outcome => Err(outcome),
    }
}

pub(super) async fn start(namespace: &Namespace, task: &Task, until: Instant, limit: Option<Duration>) -> Result<(), Box<dyn Error + Send + Sync>> {
    tokio::select! {
        outcome = task.supervise(until, limit, async || Ok(Dispatch::Start)) => outcome.and_then(|outcome| Err(format!("the program was over at once: {outcome}").into())),
        ready = wait_ready(namespace, &task.attempt().name) => ready.map(drop),
    }
}

pub(super) async fn give_word(namespace: &Namespace) -> Result<(), KubernetesError> {
    namespace.capture(NAME, None, &["touch".to_owned(), "/tmp/word".to_owned()], None, Limits { .. }).await.map(drop)
}

pub(super) async fn remove(namespace: &Namespace, task: Task) -> Result<(), Box<dyn Error + Send + Sync>> {
    let Attempt { name, uid } = task.attempt().clone();
    task.remove().await?;
    wait_for(namespace.objects::<Pod>(), &name, conditions::is_deleted(&uid)).await.map(drop)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [OUTCOMES]

#[rstest]
#[case::a_status_of_its_own("exit 3", None, (3, None))]
#[case::success_as_the_answer_to_its_time_limit("trap 'exit 0' TERM; sleep 60 & wait", Some(Duration::from_secs(1)), (0, Some(ExitCause::TimeLimit)))]
#[case::too_little_memory("exec dd if=/dev/zero of=/dev/null bs=64M count=1", None, (137, Some(ExitCause::OutOfMemory)))]
#[tokio::test]
async fn an_ended_task_has_its_status_and_the_cause(#[case] script: &str, #[case] limit: Option<Duration>, #[case] want: (u32, Option<ExitCause>)) -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("outcome").await?;
    let task = prepare(&namespace, &Program { memory: NonZero::new(32 << 20), ..shared.program(script) }).await?;
    assert_eq!(ended(supervise(&task, limit, Dispatch::Start).await?), Ok(want));
    Ok(())
}

#[tokio::test]
async fn a_program_that_the_image_lacks_never_ran() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("refusal").await?;
    let task = prepare(&namespace, &Program { command: Some(nev!["/missing".to_owned()]), ..shared.program("") }).await?;
    assert_matches!(supervise(&task, None, Dispatch::Start).await?, Outcome::Refused(Obstacle::Container(reason)) if reason.contains("/missing"));
    Ok(())
}

#[tokio::test]
async fn a_program_without_its_file_never_ran_for_the_missing_secret() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("contents").await?;
    let files = BTreeMap::from([("/etc/settings".to_owned(), File { contents: b"key = 1".to_vec().into(), .. })]);
    let workload = Program { files, ..shared.program("cat /etc/settings") }.workload(NAME, &BTreeMap::new());
    let secret = workload.secrets.first().map(ResourceExt::name_any).ok_or("no secret holds the file")?;
    let task = namespace.prepare_task(NAME, workload).await?;
    namespace.objects::<Secret>().delete(&secret, &DeleteParams::default()).await?;

    let outcome = task.supervise(Instant::now() + Duration::from_secs(5), None, async || Ok::<_, KubernetesError>(Dispatch::Start)).await?;
    assert_matches!(outcome, Outcome::Refused(Obstacle::Waiting(reason)) if reason.contains(&secret));
    Ok(())
}

// --- [PREPARATION]

#[tokio::test]
async fn a_waiting_task_takes_a_changed_login_and_runs_once() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("login").await?;
    let program = |password: &[u8]| Program { login: Some(Login { username: "deployer".to_owned(), password: password.to_vec().into() }), ..shared.program("echo ran") };
    let former = prepare(&namespace, &program(b"former")).await?;
    let task = prepare(&namespace, &program(b"rotated")).await?;

    assert_eq!((supervise(&former, None, Dispatch::Start).await?, task.progress().await?), (Outcome::Missing, Progress::Prepared));
    assert_eq!((ended(supervise(&task, None, Dispatch::Start).await?), task.output(10).await?.as_deref()), (Ok((0, None)), Some("ran\n")));
    assert_eq!(namespace.tasks().await?.len(), 1);
    Ok(())
}

// --- [SUPERVISION]

#[tokio::test]
async fn a_started_task_belongs_to_whoever_follows_it() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("succession").await?;
    let program = shared.program(WAITS_FOR_WORD);
    let task = prepare(&namespace, &program).await?;
    start(&namespace, &task, deadline(), None).await?;

    assert_matches!(prepare(&namespace, &program).await, Err(KubernetesError::Exists { .. }));
    let successor = SharedCluster::of_this_run().await?.cluster.namespace(namespace.name(), namespace.owner().clone()).task(task.attempt().clone());
    let (outcome, word) = tokio::join!(supervise(&successor, None, Dispatch::Retire), give_word(&namespace));
    word?;
    assert_eq!((ended(outcome?), successor.output(10).await?.as_deref()), (Ok((0, None)), Some("ran\n")));

    remove(&namespace, successor).await?;
    assert_eq!((task.progress().await?, namespace.tasks().await?.len()), (Progress::Ended(Outcome::Missing), 0));
    Ok(())
}

#[tokio::test]
async fn a_task_nobody_follows_still_ends_at_its_limit() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("limit").await?;
    let task = prepare(&namespace, &shared.program("trap 'exit 0' TERM; sleep 60 & wait")).await?;
    start(&namespace, &task, Instant::now() + Duration::from_secs(5), Some(Duration::from_secs(1))).await?;

    let is_over = |pod: Option<&Pod>| pod.and_then(|pod| pod.status.as_ref()?.phase.as_deref()) == Some("Failed");
    wait_for(namespace.objects::<Pod>(), NAME, is_over).await?;
    assert_eq!(ended(supervise(&task, None, Dispatch::Start).await?), Ok((0, Some(ExitCause::TimeLimit))));
    Ok(())
}

#[rstest]
#[case::a_withdrawal_first(Dispatch::Retire, Dispatch::Start, Err(Outcome::Retired))]
#[case::a_start_first(Dispatch::Start, Dispatch::Retire, Ok((0, None)))]
#[tokio::test]
async fn a_start_and_a_withdrawal_between_two_requests_of_each_other_agree(
    #[case] first: Dispatch,
    #[case] second: Dispatch,
    #[case] want: Result<(u32, Option<ExitCause>), Outcome>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("race").await?;
    let task = prepare(&namespace, &shared.program("sleep 3")).await?;
    let (rival, home) = (task.clone(), namespace.clone());
    let interrupted = before_first_change(namespace.cluster(), move || {
        let (rival, home) = (rival.clone(), home.clone());
        async move {
            match first {
                Dispatch::Start => start(&home, &rival, deadline(), None).await,
                Dispatch::Retire => supervise(&rival, None, first).await.map(drop),
            }
        }
    });
    let late = interrupted.namespace(namespace.name(), namespace.owner().clone()).task(task.attempt().clone());
    let outcomes = [supervise(&late, None, second).await?, supervise(&task, None, second).await?];
    assert_eq!(outcomes.map(ended), [want.clone(), want], "{first:?} between the requests of {second:?}");
    Ok(())
}

#[tokio::test]
async fn a_supervisor_that_lost_its_lease_starts_nothing() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("lease").await?;
    let task = prepare(&namespace, &shared.program("echo ran")).await?;
    let fenced = shared.cluster.clone().fenced(|| async { Err("the lease belongs to another controller".into()) }.boxed());
    let former = fenced.namespace(namespace.name(), namespace.owner().clone()).task(task.attempt().clone());

    let refused = former.supervise(deadline(), None, async || Ok::<_, KubernetesError>(Dispatch::Start)).await;
    assert_eq!((refused.map_err(|failure| failure.kind()), task.progress().await?), (Err(ErrorKind::Interrupted), Progress::Prepared));
    assert_eq!((ended(supervise(&task, None, Dispatch::Start).await?), task.output(10).await?.as_deref()), (Ok((0, None)), Some("ran\n")));
    Ok(())
}

// --- [REMOVAL]

#[rstest]
#[case::with_its_outcome_kept(Removal::Deletion, Outcome::Retired)]
#[case::without_a_trace(Removal::Purge, Outcome::Missing)]
#[case::for_the_task_of_another_project(Removal::Replacement, Outcome::Missing)]
#[tokio::test]
async fn a_task_that_somebody_removes_right_before_its_start_never_runs(#[case] removal: Removal, #[case] want: Outcome) -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("removal").await?;
    let neighbor = namespace.cluster().namespace(namespace.name(), project("billing")?);
    let program = shared.program("echo ran");
    let task = prepare(&namespace, &program).await?;
    let pods = namespace.objects::<Pod>();

    let outcome = task
        .supervise(deadline(), None, async || {
            pods.delete(NAME, &DeleteParams::default()).await?;
            if removal != Removal::Deletion {
                pods.patch(NAME, &PatchParams::default(), &Patch::Merge(json!({ "metadata": { "finalizers": null } }))).await?;
                wait_for(pods.clone(), NAME, conditions::is_deleted(&task.attempt().uid)).await?;
            }
            if removal == Removal::Replacement {
                prepare(&neighbor, &program).await?;
            }
            Ok::<_, Box<dyn Error + Send + Sync>>(Dispatch::Start)
        })
        .await?;
    let theirs = neighbor.tasks().await?.into_iter().map(|(_, progress)| progress).collect::<Vec<_>>();
    assert_eq!((outcome, theirs), (want, vec![Progress::Prepared; usize::from(removal == Removal::Replacement)]));
    Ok(())
}
