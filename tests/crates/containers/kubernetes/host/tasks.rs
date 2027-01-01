use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{Pod, Secret};
use kube::ResourceExt;
use kube::api::DeleteParams;
use nonempty_collections::nev;
use rstest::rstest;
use tokio::time::Instant;
use zirbana_faults::Fault;
use zirbana_kubernetes::program::{File, Login, Program};
use zirbana_kubernetes::tasks::{Dispatch, Exit, ExitCause, Outcome, Progress};
use zirbana_kubernetes::{KubernetesError, Obstacle};
use zirbana_kubernetes_tests::{SharedCluster, behind, deadline, eventually, project, wait_for, wait_ready};

use crate::host::{TASK, WAITS_FOR_WORD, begin, give_word, prepare, remove, supervise};

// --- [VALUES] --------------------------------------------------------------------------

const STOPS_WITH_SUCCESS: &str = "trap 'exit 0' TERM; sleep 60 & wait";

// --- [TESTS] ---------------------------------------------------------------------------

// --- [OUTCOMES]

#[rstest]
#[case::a_status_of_its_own("exit 3", None, 3, |_: Option<&str>, cause: Option<&ExitCause>| cause.is_none())]
#[case::success_as_the_answer_to_its_time_limit(STOPS_WITH_SUCCESS, Some(Duration::from_secs(1)), 0, |_: Option<&str>, cause: Option<&ExitCause>| cause == Some(&ExitCause::TimeLimit))]
#[case::too_little_memory_as_far_as_its_node_knows(
    "exec dd if=/dev/zero of=/dev/null bs=64M count=1",
    None,
    137,
    |reason: Option<&str>, cause: Option<&ExitCause>| match cause {
        Some(ExitCause::OutOfMemory) => reason == Some("OOMKilled"),
        Some(ExitCause::Runtime(_)) => reason != Some("OOMKilled"),
        Some(ExitCause::TimeLimit) | None => false,
    }
)]
#[tokio::test]
async fn an_ended_task_has_its_status_and_the_cause(
    #[case] script: &str,
    #[case] limit: Option<Duration>,
    #[case] status: u32,
    #[case] is_cause: fn(Option<&str>, Option<&ExitCause>) -> bool,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, namespace) = SharedCluster::with_namespace("outcome").await?;
    let task = prepare(&namespace, &Program { memory: NonZero::new(32 << 20), ..shared.program(script) }).await?;
    let outcome = supervise(&task, limit, Dispatch::Start).await?;
    let told = namespace.objects::<Pod>().get(TASK).await?.status.and_then(|status| status.container_statuses).unwrap_or_default();
    let reason = told.iter().find_map(|container| container.state.as_ref()?.terminated.as_ref()?.reason.as_deref());
    assert_matches!(&outcome, Outcome::Exited { exit, .. } if exit.status == status && is_cause(reason, exit.cause.as_ref()), "its node says {reason:?}");
    Ok(())
}

#[tokio::test]
async fn a_task_that_cannot_start_never_ran_and_names_what_it_lacks() -> Result<(), Box<dyn Error + Send + Sync>> {
    const NAME: &str = "without-its-file";
    let (shared, namespace) = SharedCluster::with_namespace("refusal").await?;
    let task = prepare(&namespace, &Program { command: Some(nev!["/missing".to_owned()]), ..shared.program("") }).await?;
    assert_matches!(supervise(&task, None, Dispatch::Start).await?, Outcome::Refused(Obstacle::Container(reason)) if reason.contains("/missing"));

    let files = BTreeMap::from([("/etc/settings".to_owned(), File { contents: b"key = 1".to_vec().into(), .. })]);
    let workload = Program { files, ..shared.program("cat /etc/settings") }.workload(NAME, &BTreeMap::new());
    let secret = workload.secrets.first().map(ResourceExt::name_any).ok_or("no secret holds the file")?;
    let task = namespace.prepare_task(workload).await?;
    namespace.objects::<Secret>().delete(&secret, &DeleteParams::default()).await?;
    let outcome = task.supervise(Instant::now() + Duration::from_secs(5), None, async || Ok::<_, KubernetesError>(Dispatch::Start)).await?;
    assert_matches!(outcome, Outcome::Refused(Obstacle::Waiting(reason)) if reason.contains(&secret));
    Ok(())
}

#[tokio::test]
async fn whoever_looks_at_a_task_from_time_to_time_learns_that_it_will_not_start_and_takes_it_back() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, namespace) = SharedCluster::with_namespace("unpulled").await?;
    let image = format!("127.0.0.1:9/missing@sha256:{:064x}", 1).parse()?;
    let task = prepare(&namespace, &Program { image, ..shared.program("echo ran") }).await?;
    task.start(deadline(), None).await?;
    let failed = eventually(async || match task.progress().await? {
        Progress::Failed(obstacle) => Ok(obstacle),
        progress => Err(progress.to_string().into()),
    });
    assert_matches!(failed.await?, Obstacle::Container(_));
    task.end(deadline()).await?;
    assert_eq!(task.progress().await?, Progress::Ended(Outcome::Retired));
    Ok(())
}

// --- [SUPERVISION]

#[tokio::test]
async fn a_waiting_task_takes_a_changed_login_and_starts_for_whoever_holds_the_lease() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, namespace) = SharedCluster::with_namespace("login").await?;
    let program = |password: &[u8]| Program { login: Some(Login { username: "deployer".to_owned(), password: password.to_vec().into() }), ..shared.program("echo ran") };
    let former = prepare(&namespace, &program(b"former")).await?;
    let task = prepare(&namespace, &program(b"rotated")).await?;
    assert_eq!(supervise(&former, None, Dispatch::Start).await?, Outcome::Unknown);
    assert_matches!(supervise(&behind(&namespace, &Fault::Unreachable.at(0)).task(task.attempt.clone()), None, Dispatch::Start).await, Err(KubernetesError::Fenced(_)));
    assert_eq!(task.progress().await?, Progress::Prepared);

    assert_matches!(supervise(&task, None, Dispatch::Start).await?, Outcome::Exited { exit: Exit { status: 0, cause: None }, .. });
    assert_eq!((task.output(10).await?.as_deref(), namespace.tasks().await?.len()), (Some("ran\n"), 1));
    Ok(())
}

#[tokio::test]
async fn a_started_task_belongs_to_whoever_follows_it() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, namespace) = SharedCluster::with_namespace("succession").await?;
    let program = shared.program(WAITS_FOR_WORD);
    let task = begin(&namespace, &program).await?;
    assert_matches!(prepare(&namespace, &program).await, Err(KubernetesError::Exists { .. }));

    let successor = namespace.task(task.attempt.to_string().parse()?);
    let (outcome, word) = tokio::join!(supervise(&successor, None, Dispatch::Retire), give_word(&namespace, TASK));
    word?;
    assert_matches!(outcome?, Outcome::Exited { exit: Exit { status: 0, cause: None }, .. }, "a program that runs is not withdrawn");
    assert_eq!(successor.output(10).await?.as_deref(), Some("ran\n"));

    remove(&namespace, successor).await?;
    assert_eq!((task.progress().await?, namespace.tasks().await?.len()), (Progress::Ended(Outcome::Unknown), 0));
    Ok(())
}

#[tokio::test]
async fn a_task_nobody_follows_still_ends_at_its_limit() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, namespace) = SharedCluster::with_namespace("limit").await?;
    let task = prepare(&namespace, &shared.program(STOPS_WITH_SUCCESS)).await?;
    task.start(Instant::now() + Duration::from_secs(5), Some(Duration::from_secs(1))).await?;

    let is_over = |pod: Option<&Pod>| pod.and_then(|pod| pod.status.as_ref()?.phase.as_deref()) == Some("Failed");
    wait_for(namespace.objects::<Pod>(), TASK, is_over).await?;
    assert_matches!(supervise(&task, None, Dispatch::Start).await?, Outcome::Exited { exit: Exit { status: 0, cause: Some(ExitCause::TimeLimit) }, .. });
    Ok(())
}

#[rstest]
#[case::a_withdrawal_first(Dispatch::Retire, Dispatch::Start)]
#[case::a_start_first(Dispatch::Start, Dispatch::Retire)]
#[tokio::test]
async fn a_start_and_a_withdrawal_between_two_requests_of_each_other_agree(#[case] first: Dispatch, #[case] second: Dispatch) -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, namespace) = SharedCluster::with_namespace("race").await?;
    let task = prepare(&namespace, &shared.program("sleep 3")).await?;
    let deciding = async || match first {
        Dispatch::Start => {
            task.start(deadline(), None).await?;
            wait_ready(&namespace, TASK).await.map(drop)
        }
        Dispatch::Retire => Ok(supervise(&task, None, first).await.map(drop)?),
    };
    let point = Fault::DelayedRequest.at(0);
    let (late, decided) = point.preempt(supervise(&behind(&namespace, &point).task(task.attempt.clone()), None, second), deciding()).await;
    decided?;
    let late = late.transpose()?;
    assert_eq!(Some(supervise(&task, None, second).await?), late);
    assert_matches!((first, late), (Dispatch::Retire, Some(Outcome::Retired)) | (Dispatch::Start, Some(Outcome::Exited { exit: Exit { status: 0, cause: None }, .. })));
    Ok(())
}

// --- [REMOVAL]

#[tokio::test]
async fn a_task_that_somebody_removes_right_before_its_start_never_runs() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (shared, namespace) = SharedCluster::with_namespace("removal").await?;
    let neighbor = namespace.cluster.namespace(&namespace.name, project("billing"));
    let program = shared.program("echo ran");

    let deleted = prepare(&namespace, &program).await?;
    let deleting = async || {
        namespace.objects::<Pod>().delete(TASK, &DeleteParams::default()).await?;
        Ok::<_, KubernetesError>(Dispatch::Start)
    };
    assert_eq!(deleted.supervise(deadline(), None, deleting).await?, Outcome::Retired, "its pod stays until somebody has read this");
    remove(&namespace, deleted).await?;

    let replaced = prepare(&namespace, &program).await?;
    let replacing = async || {
        remove(&namespace, replaced.clone()).await?;
        prepare(&neighbor, &program).await?;
        Ok::<_, Box<dyn Error + Send + Sync>>(Dispatch::Start)
    };
    let outcome = replaced.supervise(deadline(), None, replacing).await?;
    let theirs = neighbor.tasks().await?.into_iter().map(|(_, progress)| progress).collect::<Vec<_>>();
    assert_eq!((outcome, theirs), (Outcome::Unknown, vec![Progress::Prepared]), "the task of the other project is not started");
    Ok(())
}
