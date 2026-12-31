use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::Pod;
use kube::runtime::wait::conditions;
use zirbana_kubernetes::claims::{AccessMode, Claim, Storage};
use zirbana_kubernetes::program::Program;
use zirbana_kubernetes::sessions::Limits;
use zirbana_kubernetes::tasks::{Attempt, Dispatch, Exit, Outcome, Task};
use zirbana_kubernetes::{KubernetesError, Namespace};
use zirbana_kubernetes_tests::{deadline, wait_for, wait_ready};

// --- [MODULES] -------------------------------------------------------------------------

mod files;
mod nodes;
mod ownership;
mod sessions;
mod tasks;
mod traffic;
mod versions;

// --- [VALUES] --------------------------------------------------------------------------

const TASK: &str = "task";

const WAITS_FOR_WORD: &str = "echo ran; until [ -e /tmp/word ]; do sleep 0.1; done";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn claim() -> Claim { Claim { name: "data".to_owned(), access: AccessMode::ReadWriteOnce, storage: Storage::Provisioned { class: None, bytes: const { NonZero::new(1 << 20).unwrap() } } } }

// --- [TASKS]

async fn prepare(namespace: &Namespace, program: &Program) -> Result<Task, KubernetesError> { namespace.prepare_task(TASK, program.workload(TASK, &BTreeMap::new())).await }

async fn begin(namespace: &Namespace, program: &Program) -> Result<Task, Box<dyn Error + Send + Sync>> {
    let task = prepare(namespace, program).await?;
    task.start(deadline(), None).await?;
    wait_ready(namespace, TASK).await?;
    Ok(task)
}

async fn supervise(task: &Task, limit: Option<Duration>, dispatch: Dispatch) -> Result<Outcome, KubernetesError> { task.supervise(deadline(), limit, async || Ok(dispatch)).await }

async fn give_word(namespace: &Namespace, pod: &str) -> Result<(), KubernetesError> { namespace.capture(pod, None, &["touch", "/tmp/word"].map(str::to_owned), None, Limits { .. }).await.map(drop) }

async fn finish(namespace: &Namespace, task: &Task) -> Result<String, Box<dyn Error + Send + Sync>> {
    give_word(namespace, TASK).await?;
    match supervise(task, None, Dispatch::Start).await? {
        Outcome::Exited(Exit { status: 0, cause: None, .. }) => Ok(task.output(usize::MAX).await?.unwrap_or_default()),
        outcome => Err(outcome.to_string().into()),
    }
}

async fn remove(namespace: &Namespace, task: Task) -> Result<(), Box<dyn Error + Send + Sync>> {
    let Attempt { name, uid } = task.attempt().clone();
    task.remove().await?;
    wait_for(namespace.objects::<Pod>(), &name, conditions::is_deleted(&uid)).await.map(drop)
}
