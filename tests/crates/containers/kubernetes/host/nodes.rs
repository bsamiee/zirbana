use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::TryFutureExt;
use k8s_openapi::api::core::v1::Pod;
use kube::api::PostParams;
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep};
use zirbana_docker_tests::{Interruption, Outage};
use zirbana_kubernetes::nodes::{Drain, Loss, Occupancy, Occupant};
use zirbana_kubernetes::program::{Exposure, Listener, Program, Workload};
use zirbana_kubernetes::tasks::{Dispatch, ExitCause, Outcome, Progress, Task};
use zirbana_kubernetes::{KubernetesError, Namespace};
use zirbana_kubernetes_tests::{OwnNode, PORT, SharedCluster, deadline, get_page, on_node, pod, wait_for, wait_ready};

use crate::host::tasks::{NAME, ended, supervise};

// --- [TYPES] ---------------------------------------------------------------------------

struct Trial {
    shared: SharedCluster,
    node: OwnNode,
    namespace: Namespace,
    task: Task,
}

impl Trial {
    async fn prepare(purpose: &str, script: &str) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let shared = SharedCluster::of_this_run().await?;
        let (node, namespace) = tokio::join!(shared.join(purpose), shared.namespace(purpose));
        let (node, namespace) = (node?, namespace?);
        let task = prepare(&node, &namespace, &shared.program(script)).await?;
        Ok(Self { shared, node, namespace, task })
    }

    async fn supervise<T>(&self, once_running: impl AsyncFnOnce() -> Result<T, Box<dyn Error + Send + Sync>>) -> Result<(Outcome, T), Box<dyn Error + Send + Sync>> {
        let event = async {
            wait_ready(&self.namespace, NAME).await?;
            once_running().await
        };
        let (outcome, event) = tokio::join!(supervise(&self.task, None, Dispatch::Start), event);
        let event = event?;
        Ok((outcome?, event))
    }

    async fn silence(&self, outage: Outage) -> Result<Interruption, Box<dyn Error + Send + Sync>> {
        let interruption = self.node.system.interrupt(outage)?;
        self.node.wait_readiness("Unknown").await?;
        Ok(interruption)
    }

    async fn wait_evicted(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
        let is_evicted = |pod: Option<&Pod>| pod.is_some_and(|pod| pod.metadata.deletion_timestamp.is_some());
        wait_for(self.namespace.objects::<Pod>(), NAME, is_evicted).await.map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn prepare(node: &OwnNode, namespace: &Namespace, program: &Program) -> Result<Task, KubernetesError> {
    namespace.prepare_task(NAME, on_node(node.hostname(), program.workload(NAME, &BTreeMap::new()))).await
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [OUTAGES]

#[tokio::test]
async fn a_task_whose_machine_restarts_is_unknown_and_runs_once() -> Result<(), Box<dyn Error + Send + Sync>> {
    let trial = Trial::prepare("restart", "echo ran >>/host/runs; sleep 60").await?;
    let (outcome, ()) = trial.supervise(async || Ok(trial.node.system.interrupt(Outage::PowerLoss)?.end()?)).await?;
    assert_eq!((outcome, trial.node.sh("cat runs")?.as_str()), (Outcome::Unknown, "ran"));
    Ok(())
}

#[tokio::test]
async fn a_task_on_a_lost_machine_is_unknown_once_the_machine_is_out_of_service() -> Result<(), Box<dyn Error + Send + Sync>> {
    let trial = Trial::prepare("loss", "echo ran >>/host/runs; sleep 60").await?;
    let Trial { shared, node, task, .. } = &trial;
    let (outcome, ()) = trial
        .supervise(async || {
            let outage = trial.silence(Outage::PowerLoss).await?;
            trial.wait_evicted().await?;
            assert_eq!(task.progress().await?, Progress::Ending { node: node.hostname().to_owned() }, "the machine is silent and may still run");
            shared.cluster.take_out_of_service(node.hostname()).await?;
            assert_eq!(supervise(task, None, Dispatch::Retire).await?, Outcome::Unknown, "before the machine is back");
            Ok(outage.end()?)
        })
        .await?;
    shared.cluster.return_to_service(node.hostname()).await?;
    node.wait_readiness("True").await?;
    assert_eq!((outcome, node.sh("cat runs")?.as_str()), (Outcome::Unknown, "ran"));
    Ok(())
}

#[tokio::test]
async fn a_frozen_machine_tells_the_end_of_its_task_when_it_goes_on() -> Result<(), Box<dyn Error + Send + Sync>> {
    let trial = Trial::prepare("freeze", "trap 'echo ended >>/host/runs; exit 0' TERM; echo ran >>/host/runs; sleep 60 & wait").await?;
    let (outcome, ()) = trial
        .supervise(async || {
            let outage = trial.silence(Outage::Freeze).await?;
            trial.wait_evicted().await?;
            assert_eq!(trial.task.progress().await?, Progress::Ending { node: trial.node.hostname().to_owned() }, "the program goes on when the machine does");
            Ok(outage.end()?)
        })
        .await?;
    assert_matches!(ended(outcome), Ok((0, Some(ExitCause::Disruption(_)))));
    assert_eq!(trial.node.sh("cat runs")?, "ran\nended");
    Ok(())
}

#[tokio::test]
async fn a_task_that_ended_by_itself_behind_a_partition_was_not_disrupted() -> Result<(), Box<dyn Error + Send + Sync>> {
    let trial = Trial::prepare("partition", "until [ -e /host/word ]; do sleep 0.1; done; echo ended >/host/end; exit 7").await?;
    let server = trial.shared.address()?;
    let (outcome, ()) = trial
        .supervise(async || {
            let outage = trial.node.system.interrupt(Outage::Partition(vec![server]))?;
            trial.node.sh("touch word; timeout 20 sh -c 'until [ -s end ]; do sleep 0.1; done'")?;
            trial.wait_evicted().await?;
            Ok(outage.end()?)
        })
        .await?;
    assert_eq!(ended(outcome), Ok((7, None)));
    Ok(())
}

// --- [ADDRESSES]

#[tokio::test]
async fn a_node_without_a_copy_answers_at_its_port() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let (node, namespace) = tokio::join!(shared.join("port"), shared.namespace("port"));
    let (node, version) = (node?, namespace?.version("web", "r1"));
    let program = shared.web("page");
    let listener = program.listener.map(|listener| Listener { exposure: Exposure::Nodes, ..listener });
    version.start(version.workload(&Program { listener, ..program }), 1, deadline()).await?;

    let backends = version.backends().await?.ok_or("the version has no service")?;
    let address = backends.nodes.get(node.hostname()).and_then(|sockets| sockets.first()).copied().ok_or("the version does not name this node")?;
    assert_eq!(version.node_ports().await?.into_iter().map(|(port, drawn)| (port, drawn.get())).collect::<Vec<_>>(), [(PORT, address.port())]);
    let until = deadline();
    let page = loop {
        match TcpStream::connect(address).and_then(get_page).await {
            Ok(page) => break page,
            Err(failure) if Instant::now() > until => return Err(failure.into()),
            Err(_) => sleep(Duration::from_millis(100)).await,
        }
    };
    assert_eq!(page, "page");
    Ok(())
}

// --- [DRAINS]

#[tokio::test]
async fn a_drain_keeps_the_copy_a_budget_needs_and_lets_a_task_finish() -> Result<(), Box<dyn Error + Send + Sync>> {
    let trial = Trial::prepare("drain", "sleep 3").await?;
    let Trial { shared, node, namespace, .. } = &trial;
    let (cluster, version) = (&shared.cluster, namespace.version("api", "r1"));
    version.start(on_node(node.hostname(), version.workload(&shared.web("r1"))), 2, deadline()).await?;
    let lone = shared.program("sleep 300");
    let Workload { template, .. } = on_node(node.hostname(), lone.workload("lone", &BTreeMap::new()));
    namespace.objects::<Pod>().create(&PostParams::default(), &Pod { spec: template.spec, ..pod("lone", &lone) }).await?;
    wait_ready(namespace, "lone").await?;

    let (outcome, left) = trial.supervise(async || Ok(cluster.drain(node.hostname(), &Drain { within: Duration::from_secs(8), .. }).await?)).await?;
    assert_matches!(
        &*left,
        [Occupant { occupancy: Occupancy::Postponed(_), .. }, Occupant { name, losses, occupancy: Occupancy::Running, .. }] if name == "lone" && *losses == BTreeSet::from([Loss::Unmanaged])
    );
    assert_eq!((ended(outcome), version.observe().await?.map(|rollout| rollout.available)), (Ok((0, None)), Some(1)));

    version.end(deadline()).await?;
    let left = cluster.drain(node.hostname(), &Drain { within: Duration::from_secs(20), accepts: BTreeSet::from([Loss::Unmanaged]) }).await?;
    assert_eq!(left, Vec::new(), "the machine can go");
    Ok(())
}
