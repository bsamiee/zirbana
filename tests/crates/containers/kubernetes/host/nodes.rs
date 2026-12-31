use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::TryFutureExt;
use futures::future::{join, join_all};
use k8s_openapi::api::core::v1::Pod;
use tokio::net::TcpStream;
use zirbana_docker_tests::Outage;
use zirbana_kubernetes::nodes::{Drain, Loss, Occupancy, Occupant};
use zirbana_kubernetes::program::{Exposure, Listener, Program, Workload};
use zirbana_kubernetes::tasks::{Dispatch, Exit, ExitCause, Outcome, Progress, Task};
use zirbana_kubernetes::{KubernetesError, Namespace, Obstacle};
use zirbana_kubernetes_tests::{OwnNode, PORT, SharedCluster, deadline, eventually, get_page, on_node, pod, run_pod, start, wait_for, wait_ready};

use crate::host::{TASK, supervise};

// --- [TYPES] ---------------------------------------------------------------------------

struct Trial {
    shared: SharedCluster,
    node: OwnNode,
    namespace: Namespace,
}

impl Trial {
    async fn begin(purpose: &str) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let shared = SharedCluster::of_this_run().await?;
        let (node, namespace) = join(shared.join(purpose), shared.namespace(purpose)).await;
        Ok(Self { shared, node: node?, namespace: namespace? })
    }

    async fn prepare(&self, name: &str, script: &str) -> Result<Task, KubernetesError> {
        let workload = self.shared.program(script).workload(name, &BTreeMap::new());
        self.namespace.prepare_task(on_node(self.node.hostname(), workload)).await
    }

    async fn supervise<T>(
        &self,
        tasks: &[&Task],
        once_running: impl AsyncFnOnce() -> Result<T, Box<dyn Error + Send + Sync>>,
    ) -> Result<(Vec<Outcome<(), Obstacle>>, T), Box<dyn Error + Send + Sync>> {
        let event = async {
            for task in tasks {
                wait_ready(&self.namespace, &task.attempt.name).await?;
            }
            once_running().await
        };
        let (outcomes, event) = join(join_all(tasks.iter().map(|task| supervise(task, None, Dispatch::Start))), event).await;
        let event = event?;
        Ok((outcomes.into_iter().collect::<Result<_, _>>()?, event))
    }

    async fn wait_evicted(&self, task: &Task) -> Result<(), Box<dyn Error + Send + Sync>> {
        let is_evicted = |pod: Option<&Pod>| pod.is_some_and(|pod| pod.metadata.deletion_timestamp.is_some());
        wait_for(self.namespace.objects::<Pod>(), &task.attempt.name, is_evicted).await.map(drop)
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [OUTAGES]

#[tokio::test]
async fn a_task_whose_machine_restarts_is_unknown_and_runs_once() -> Result<(), Box<dyn Error + Send + Sync>> {
    let trial = Trial::begin("restart").await?;
    let task = trial.prepare(TASK, "echo ran >>/host/runs; sleep 60").await?;
    let (outcomes, ()) = trial.supervise(&[&task], async || Ok(trial.node.system.interrupt(Outage::PowerLoss)?.end()?)).await?;
    assert_eq!((outcomes, trial.node.sh("cat runs")?.as_str()), (vec![Outcome::Unknown], "ran"));
    Ok(())
}

#[tokio::test]
async fn a_task_on_a_lost_machine_is_unknown_once_the_machine_is_out_of_service() -> Result<(), Box<dyn Error + Send + Sync>> {
    let trial = Trial::begin("loss").await?;
    let Trial { shared: SharedCluster { cluster, .. }, node, .. } = &trial;
    let task = trial.prepare(TASK, "echo ran >>/host/runs; sleep 60").await?;
    let losing = async || {
        let outage = node.system.interrupt(Outage::PowerLoss)?;
        trial.wait_evicted(&task).await?;
        assert_eq!(task.progress().await?, Progress::Ending { node: node.hostname().to_owned() }, "the machine is silent and may still run");
        cluster.take_out_of_service(node.hostname()).await?;
        assert_eq!(supervise(&task, None, Dispatch::Retire).await?, Outcome::Unknown, "before the machine is back");
        Ok::<_, Box<dyn Error + Send + Sync>>(outage.end()?)
    };
    let (outcomes, ()) = trial.supervise(&[&task], losing).await?;
    cluster.return_to_service(node.hostname()).await?;
    node.wait_ready().await?;
    assert_eq!((outcomes, node.sh("cat runs")?.as_str()), (vec![Outcome::Unknown], "ran"));
    Ok(())
}

#[tokio::test]
async fn a_machine_behind_a_partition_tells_afterwards_which_task_ended_by_itself() -> Result<(), Box<dyn Error + Send + Sync>> {
    let trial = Trial::begin("partition").await?;
    let ended = trial.prepare("ended", "until [ -e /host/word ]; do sleep 0.1; done; echo ended >/host/end; exit 7").await?;
    let evicted = trial.prepare("evicted", "trap 'echo ended >>/host/runs; exit 0' TERM; echo ran >>/host/runs; sleep 60 & wait").await?;
    let server = trial.shared.address()?;
    let parting = async || {
        let outage = trial.node.system.interrupt(Outage::Partition(vec![server]))?;
        trial.node.sh("touch word; timeout 20 sh -c 'until [ -s end ]; do sleep 0.1; done'")?;
        trial.wait_evicted(&ended).await?;
        trial.wait_evicted(&evicted).await?;
        Ok::<_, Box<dyn Error + Send + Sync>>(outage.end()?)
    };
    let (outcomes, ()) = trial.supervise(&[&ended, &evicted], parting).await?;
    assert_matches!(&*outcomes, [Outcome::Exited { exit: Exit { status: 7, cause: None }, .. }, Outcome::Exited { exit: Exit { status: 0, cause: Some(ExitCause::Runtime(_)) }, .. }]);
    assert_eq!(trial.node.sh("cat runs")?, "ran\nended");
    Ok(())
}

// --- [DRAINS]

#[tokio::test]
async fn a_drain_keeps_the_copy_a_budget_needs_and_lets_a_task_finish_while_other_nodes_lead_visitors() -> Result<(), Box<dyn Error + Send + Sync>> {
    let trial = Trial::begin("drain").await?;
    let Trial { shared, node, namespace } = &trial;
    let (task, version) = (trial.prepare(TASK, "sleep 3").await?, namespace.version("api", "r1"));
    let program = shared.web("r1");
    let listener = program.listener.map(|listener| Listener { exposure: Exposure::Nodes, ..listener });
    start(&version, on_node(node.hostname(), version.workload(&Program { listener, ..program })), 2).await?;
    let nodes = async || Ok::<_, KubernetesError>(version.backends().await?.unwrap_or_default().nodes);
    let entrances = nodes().await?;
    let server = entrances.get("server").and_then(BTreeSet::first).ok_or("a node without a copy leads visitors too")?;
    assert_eq!(eventually(async || Ok(TcpStream::connect(server).and_then(get_page).await?)).await?, "r1");
    assert_eq!(version.node_ports().await?.get(&PORT).map(|port| port.get()), Some(server.port()));

    let lone = shared.program("sleep 300");
    let Workload { template, .. } = on_node(node.hostname(), lone.workload("lone", &BTreeMap::new()));
    run_pod(namespace, &Pod { spec: template.spec, ..pod("lone", &lone) }).await?;
    let (outcomes, left) = trial.supervise(&[&task], async || Ok(shared.cluster.drain(node.hostname(), &Drain { within: Duration::from_secs(8), .. }).await?)).await?;
    assert_matches!(&*outcomes, [Outcome::Exited { exit: Exit { status: 0, cause: None }, .. }]);
    assert_matches!(
        &*left,
        [Occupant { occupancy: Occupancy::Postponed(_), .. }, Occupant { name, losses, occupancy: Occupancy::Running, .. }] if name == "lone" && *losses == BTreeSet::from([Loss::Unmanaged])
    );
    assert_eq!(version.observe().await?.map(|rollout| rollout.available), Some(1));
    assert_eq!([entrances, nodes().await?].map(|entrances| entrances.contains_key(node.hostname())), [true, false], "nobody is led to a node under maintenance");

    version.end(deadline()).await?;
    let left = shared.cluster.drain(node.hostname(), &Drain { within: Duration::from_secs(20), accepts: BTreeSet::from([Loss::Unmanaged]) }).await?;
    assert_eq!(left, Vec::new(), "the machine can go");
    Ok(())
}
