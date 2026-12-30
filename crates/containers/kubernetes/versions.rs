use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::ops::ControlFlow;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use futures::future::join;
use futures::{Stream, StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use k8s_openapi::api::apps::v1::{Deployment, DeploymentCondition, DeploymentSpec, DeploymentStrategy, RollingUpdateDeployment};
use k8s_openapi::api::core::v1::{ContainerStatus, Event, Pod, PodTemplateSpec, Service, ServicePort, ServiceSpec};
use k8s_openapi::api::policy::v1::{PodDisruptionBudget, PodDisruptionBudgetSpec};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, Time};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::api::{DeleteParams, ObjectMeta, Patch, PatchParams, Preconditions};
use kube::core::Selector;
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Resource, ResourceExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::{Instant, sleep};

use crate::claims::AccessMode;
use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};
use crate::nodes::Readiness;
use crate::objects::{Object, instant, until};
use crate::obstacles::{Obstacle, is_ended};
use crate::program::{Exposure, Listener, Program, Workload, claims, seconds, takes_gpus};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Version {
    pub(crate) namespace: Namespace,
    program: String,
    id: String,
    name: String,
}

#[derive(Debug, Clone)]
pub struct Rollout {
    pub version: Version,
    pub copies: u32,
    pub available: u32,
    pub ending: u32,
    pub pods: Vec<PodStatus>,
    pub obstacle: Option<Obstacle>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodStatus {
    pub name: String,
    pub node: Option<String>,
    pub created: Timestamp,
    pub state: PodState,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum PodState {
    #[display("it is ready")]
    Ready,
    #[display("{_0}")]
    Unready(Obstacle),
    #[display("it is ending")]
    Ending,
}

impl PodStatus {
    fn new(pod: &Pod, warnings: &[Event]) -> Self {
        let state = match pod.metadata.deletion_timestamp {
            Some(_) => PodState::Ending,
            None => Obstacle::of(pod, warnings).map_or(PodState::Ready, PodState::Unready),
        };
        let created = pod.metadata.creation_timestamp.as_ref().map_or(Timestamp::UNIX_EPOCH, instant);
        Self { name: pod.name_any(), node: pod.spec.as_ref().and_then(|spec| spec.node_name.clone()), created, state }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Progress {
    #[display("it is ready")]
    Ready,
    #[display("{_0}")]
    Pending(Obstacle),
    #[display("it will not become ready: {_0}")]
    Failed(Obstacle),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Backends {
    pub cluster: BTreeSet<SocketAddr>,
    pub nodes: BTreeMap<String, BTreeSet<SocketAddr>>,
}

impl Rollout {
    fn new<'pod>(version: Version, deployment: &Deployment, pods: impl IntoIterator<Item = &'pod Pod>, warnings: &[Event]) -> Self {
        let status = deployment.status.clone().unwrap_or_default();
        let count = |count: Option<i32>| count.unwrap_or_default().unsigned_abs();
        let [running, updated, available, ending] = [status.replicas, status.updated_replicas, status.available_replicas, status.terminating_replicas].map(count);
        let copies = deployment.spec.replicas.map_or(1, i32::unsigned_abs);
        let is_leaving = deployment.metadata.deletion_timestamp.is_some();
        let is_paused = is_paused(deployment);
        let is_complete = !is_leaving && !is_paused && status.observed_generation >= deployment.metadata.generation && [running, updated, available] == [copies; 3];
        let refused = refusal(deployment).map(|condition| Obstacle::Refused(condition.message.clone().unwrap_or_default()));
        let interrupted = is_paused.then_some(Obstacle::Interrupted);
        let pods = pods.into_iter().filter(|pod| pod.metadata.deletion_timestamp.is_some() || !is_ended(pod)).map(|pod| PodStatus::new(pod, warnings));
        let pods = pods.sorted_by(|left, right| (left.created, &left.name).cmp(&(right.created, &right.name))).collect_vec();
        let leaving = pods.iter().map(|pod| u32::from(pod.state == PodState::Ending)).sum::<u32>();
        let ending = leaving.max(ending + if is_leaving { running } else { running.saturating_sub(copies) });
        let obstacles = pods.iter().filter_map(|pod| if let PodState::Unready(obstacle) = &pod.state { Some(obstacle.clone()) } else { None }).chain(refused).chain(interrupted);
        let remaining = || if ending > 0 { Obstacle::Ending(ending) } else { Obstacle::Starting };
        let obstacle = (!is_complete || ending > 0).then(|| obstacles.min_by_key(Obstacle::severity).unwrap_or_else(remaining));
        Self { version, copies, available, ending, pods, obstacle }
    }
}

// --- [JUDGMENT]

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Applied {
    workload: String,
    ready_within: Option<Duration>,
}

impl Applied {
    const ANNOTATION: &str = concat!(env!("CARGO_PKG_NAME"), "/workload");

    fn read(deployment: &Deployment) -> Option<Self> { serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(deployment.annotations().get(Self::ANNOTATION)?)).ok() }
}

struct Observation {
    deployment: Deployment,
    pods: Vec<Pod>,
    warnings: Vec<Event>,
    at: Timestamp,
}

impl Observation {
    fn rollout(&self, version: &Version) -> Rollout { Rollout::new(version.clone(), &self.deployment, &self.pods, &self.warnings) }

    fn progress(&self, version: &Version) -> Progress {
        let failed = || self.failure(&version.namespace.owner.field_manager());
        self.rollout(version).obstacle.map_or(Progress::Ready, |obstacle| failed().map_or(Progress::Pending(obstacle), Progress::Failed))
    }

    fn failure(&self, manager: &str) -> Option<Obstacle> {
        let Self { deployment, pods, warnings, .. } = self;
        if deployment.metadata.deletion_timestamp.is_some() || has_completed(deployment) {
            return None;
        }
        let min_ready = Duration::from_secs(deployment.spec.min_ready_seconds.map_or(0, |seconds| seconds.unsigned_abs().into()));
        let ready_within = Applied::read(deployment).and_then(|applied| applied.ready_within);
        let interrupted = is_paused(deployment).then(|| (Obstacle::Interrupted, applied_at(deployment, manager)));
        let refused = refusal(deployment).map(|condition| (Obstacle::Refused(condition.message.clone().unwrap_or_default()), condition.last_transition_time.as_ref().map(instant)));
        let whole = interrupted.into_iter().chain(refused).filter_map(|(obstacle, since)| Some((since?, obstacle.patience()?, obstacle)));
        let copies = pods.iter().filter(|pod| pod.metadata.deletion_timestamp.is_none() && !is_ended(pod) && !was_ready(pod, min_ready)).filter_map(|pod| {
            let obstacle = Obstacle::of(pod, warnings)?;
            let limit = obstacle.patience().or_else(|| ready_within.filter(|_| starting(pod).is_some()))?;
            Some((failing_since(pod, &obstacle, warnings)?, limit, obstacle))
        });
        let is_over = |&(since, limit, _): &(Timestamp, Duration, Obstacle)| Duration::try_from(self.at.duration_since(since)).is_ok_and(|waited| waited > limit);
        whole.chain(copies).filter(is_over).map(|(.., obstacle)| obstacle).min_by_key(Obstacle::severity)
    }
}

fn is_paused(deployment: &Deployment) -> bool { deployment.spec.paused == Some(true) }

const COMPLETED: &str = concat!(env!("CARGO_PKG_NAME"), "/completed");

fn has_completed(deployment: &Deployment) -> bool {
    let mut conditions = deployment.status.iter().flat_map(|status| status.conditions.iter().flatten());
    conditions.any(|condition| condition.reason.as_deref() == Some("NewReplicaSetAvailable")) || deployment.annotations().contains_key(COMPLETED)
}

fn completion(deployment: &Deployment) -> Option<(String, String)> { has_completed(deployment).then(|| (COMPLETED.to_owned(), true.to_string())) }

const fn progress_deadline(copies: u16) -> i32 {
    const DEFAULT: i32 = 600;
    match copies {
        0 => i32::MAX,
        _ => DEFAULT,
    }
}

fn refusal(deployment: &Deployment) -> Option<&DeploymentCondition> {
    let status = deployment.status.as_ref().filter(|status| status.replicas.unwrap_or_default() < deployment.spec.replicas.unwrap_or(1))?;
    status.conditions.iter().flatten().find(|condition| condition.type_.as_deref() == Some("ReplicaFailure") && condition.status.as_deref() == Some("True"))
}

fn applied_at(deployment: &Deployment, manager: &str) -> Option<Timestamp> {
    let entries = deployment.managed_fields().iter().filter(|entry| entry.manager.as_deref() == Some(manager) && entry.operation.as_deref() == Some("Apply"));
    entries.filter_map(|entry| entry.time.as_ref()).map(instant).max()
}

fn was_ready(pod: &Pod, min_ready: Duration) -> bool {
    let status = pod.status.as_ref();
    let changed = status.and_then(|status| status.conditions.iter().flatten().find(|condition| condition.type_ == "Ready")?.last_transition_time.as_ref());
    changed.zip(status.and_then(|status| status.start_time.as_ref())).is_some_and(|(changed, accepted)| changed > accepted) && longest_run(pod) >= min_ready
}

fn longest_run(pod: &Pod) -> Duration {
    let runs = program(pod).into_iter().flat_map(|container| container.state.iter().chain(&container.last_state)).filter_map(|state| state.terminated.as_ref());
    let runs = runs.filter_map(|run| Duration::try_from(instant(run.finished_at.as_ref()?).duration_since(instant(run.started_at.as_ref()?))).ok());
    runs.max().unwrap_or_default()
}

fn program(pod: &Pod) -> Option<&ContainerStatus> { pod.status.iter().flat_map(|status| status.container_statuses.iter().flatten()).find(|container| container.name == Program::CONTAINER) }

fn starting(pod: &Pod) -> Option<&Time> { program(pod).filter(|container| !container.ready)?.state.as_ref()?.running.as_ref()?.started_at.as_ref() }

fn latest_change(pod: &Pod) -> Option<Timestamp> {
    let containers = pod.status.iter().flat_map(|status| status.init_container_statuses.iter().chain(&status.container_statuses).flatten());
    let times = containers.flat_map(|container| container.state.iter().chain(&container.last_state)).flat_map(|state| {
        let started = state.running.as_ref().and_then(|running| running.started_at.as_ref());
        started.into_iter().chain(state.terminated.as_ref().and_then(|ended| ended.finished_at.as_ref()))
    });
    times.map(instant).max()
}

fn failing_since(pod: &Pod, obstacle: &Obstacle, warnings: &[Event]) -> Option<Timestamp> {
    const CONTAINERS: &str = "/f:status/f:containerStatuses";
    let warning = match obstacle {
        Obstacle::Container(_) => Some("Failed"),
        Obstacle::Exited { .. } => Some("BackOff"),
        Obstacle::Refused(_) | Obstacle::Interrupted | Obstacle::Unhealthy(_) | Obstacle::Unschedulable(_) | Obstacle::Ending(_) | Obstacle::Waiting(_) | Obstacle::Starting => None,
    };
    let own = warnings.iter().filter(|event| event.involved_object.uid == pod.metadata.uid && warning.is_some() && event.reason.as_deref() == warning);
    let warned = own.filter_map(|event| event.metadata.creation_timestamp.as_ref()).map(instant).min();
    let entries = pod.managed_fields().iter().filter(|entry| entry.fields_v1.as_ref().is_some_and(|fields| fields.0.pointer(CONTAINERS).is_some()));
    let reported = entries.filter_map(|entry| entry.time.as_ref()).map(instant).max();
    let started = starting(pod).map(instant);
    let running = started.filter(|_| obstacle.patience().is_none()).zip(latest_change(pod)).map_or_default(|(started, latest)| latest.duration_since(started));
    let begun = reported.and_then(|reported| reported.checked_sub(running).ok()).or(started);
    warned.into_iter().chain(begun).min()
}

// --- [VERSIONS]

impl Version {
    pub const PROGRAM: &str = "app.kubernetes.io/name";
    const ID: &str = "app.kubernetes.io/version";

    #[must_use]
    pub const fn namespace(&self) -> &Namespace { &self.namespace }

    #[must_use]
    pub fn program(&self) -> &str { &self.program }

    #[must_use]
    pub fn id(&self) -> &str { &self.id }

    #[must_use]
    pub fn name(&self) -> &str { &self.name }

    #[must_use]
    pub fn labels(&self) -> BTreeMap<String, String> {
        let own = [(Self::PROGRAM, &self.program), (Self::ID, &self.id)].map(|(key, value)| (key.to_owned(), value.clone()));
        self.namespace.owner.labels().into_iter().chain(own).collect()
    }

    pub(crate) fn selector(&self) -> String { self.labels().into_iter().collect::<Selector>().to_string() }

    #[must_use]
    pub fn workload(&self, program: &Program) -> Workload { program.workload(&self.name, &self.labels()) }

    fn metadata(&self) -> ObjectMeta { ObjectMeta { labels: Some(self.labels()), name: Some(self.name.clone()), ..ObjectMeta::default() } }

    fn selected(&self) -> LabelSelector { LabelSelector { match_expressions: None, match_labels: Some(self.labels()) } }

    pub(crate) fn deployment(&self, template: PodTemplateSpec, copies: u16, min_ready: Duration, strategy: DeploymentStrategy) -> Deployment {
        let spec = DeploymentSpec {
            min_ready_seconds: Some(seconds(min_ready)),
            progress_deadline_seconds: Some(progress_deadline(copies)),
            replicas: Some(copies.into()),
            revision_history_limit: Some(0),
            selector: self.selected(),
            strategy: Some(strategy),
            template,
            ..DeploymentSpec::default()
        };
        Deployment { metadata: self.metadata(), spec, status: None }
    }

    pub(crate) fn service(&self, listener: Listener) -> Service {
        let port = listener.port.get().into();
        let kind = match listener.exposure {
            Exposure::Cluster => "ClusterIP",
            Exposure::Nodes => "NodePort",
        };
        let spec = ServiceSpec {
            ip_family_policy: Some("PreferDualStack".to_owned()),
            ports: Some(vec![ServicePort { app_protocol: listener.protocol.stated(), port, protocol: Some("TCP".to_owned()), target_port: Some(IntOrString::Int(port)), ..ServicePort::default() }]),
            selector: Some(self.labels()),
            type_: Some(kind.to_owned()),
            ..ServiceSpec::default()
        };
        Service { metadata: self.metadata(), spec: Some(spec), status: None }
    }

    pub(crate) fn disruption_budget(&self) -> PodDisruptionBudget {
        let spec = PodDisruptionBudgetSpec {
            max_unavailable: Some(IntOrString::Int(1)),
            selector: Some(self.selected()),
            unhealthy_pod_eviction_policy: Some("AlwaysAllow".to_owned()),
            ..PodDisruptionBudgetSpec::default()
        };
        PodDisruptionBudget { metadata: self.metadata(), spec: Some(spec), status: None }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Namespace {
    #[must_use]
    pub fn version(&self, program: impl Into<String>, id: impl Into<String>) -> Version {
        let (program, id) = (program.into(), id.into());
        let name = format!("{program}-{id}");
        Version { namespace: self.clone(), program, id, name }
    }

    pub async fn versions(&self) -> Result<Vec<Rollout>, KubernetesError> {
        let deployments = self.list::<Deployment>(Version::ID).await?;
        let (pods, warnings) = join(self.list::<Pod>(Version::ID), self.warnings()).await;
        let (pods, warnings) = (pods?, warnings?);
        let rollouts = deployments.into_iter().filter_map(|deployment| {
            let [program, id] = [Version::PROGRAM, Version::ID].map(|label| deployment.labels().get(label).cloned());
            let version = Version { namespace: self.clone(), program: program?, id: id?, name: deployment.name_any() };
            let labels = version.labels();
            let own = pods.iter().filter(|pod| labels.iter().all(|(label, value)| pod.labels().get(label) == Some(value)));
            Some(Rollout::new(version, &deployment, own, &warnings))
        });
        Ok(rollouts.collect())
    }

    async fn warnings(&self) -> Result<Vec<Event>, KubernetesError> { self.events("type=Warning,involvedObject.kind=Pod").await }
}

// --- [LIFECYCLE]

impl Version {
    pub async fn start(&self, workload: Workload, copies: u16, deadline: Instant) -> Result<(), KubernetesError> {
        self.namespace.vacated(&self.name, deadline, remainder).await?;
        Box::pin(self.apply(workload, copies)).await?;
        self.settled(deadline).await
    }

    pub async fn scale(&self, copies: u16, deadline: Instant) -> Result<(), KubernetesError> {
        self.resize(copies).await?;
        self.settled(deadline).await
    }

    pub async fn end(&self, deadline: Instant) -> Result<(), KubernetesError> {
        let Some(current) = self.namespace.owned::<Deployment>(&self.name).await? else { return Ok(()) };
        let params = DeleteParams::foreground().preconditions(Preconditions { resource_version: None, uid: current.uid() });
        self.namespace.objects::<Deployment>().delete_opt(&self.name, &params).await?;
        self.namespace.vacated(&self.name, deadline, remainder).await
    }

    async fn settled(&self, deadline: Instant) -> Result<(), KubernetesError> {
        until(self.object(), deadline, self.standings(), |progress| match progress {
            Progress::Ready => ControlFlow::Break(Ok(())),
            Progress::Pending(obstacle) => ControlFlow::Continue(obstacle),
            Progress::Failed(obstacle) => ControlFlow::Break(Err(KubernetesError::RolloutFailed { object: self.object(), obstacle })),
        })
        .await
    }

    fn standings(&self) -> impl Stream<Item = Result<Progress, KubernetesError>> + Send {
        const RESYNC: Duration = Duration::from_secs(5);
        const BATCH: usize = 64;
        let config = watcher::Config::default().labels(&self.selector());
        let deployments = watcher(self.namespace.objects::<Deployment>(), config.clone()).default_backoff().map(drop);
        let pods = watcher(self.namespace.objects::<Pod>(), config).default_backoff().map(drop);
        let changes = stream::select(stream::select(deployments, pods), stream::repeat(()).then(|()| sleep(RESYNC)));
        changes.ready_chunks(BATCH).then(|_| self.progress())
    }

    // --- [CHANGES]

    pub async fn apply(&self, workload: Workload, copies: u16) -> Result<(), KubernetesError> {
        const STARTED: &str = concat!(env!("CARGO_PKG_NAME"), "/started");
        let (namespace, current) = (&self.namespace, self.current().await?);
        let applied = Applied { workload: workload.digest(), ready_within: workload.ready_within };
        let completed = current.as_ref().and_then(completion);
        let Workload { template, secrets, listener, min_ready, .. } = workload;
        let strategy = self.strategy(&template).await?;
        let deployment = self.deployment(template, copies, min_ready, strategy);
        let described = |name: &str, text: String| ObjectMeta { annotations: Some(iter::once((name.to_owned(), text)).chain(completed.clone()).collect()), ..deployment.metadata.clone() };
        let owner = match current.filter(|current| !is_paused(current)) {
            Some(current) => current,
            None => {
                let paused = DeploymentSpec { paused: Some(true), ..deployment.spec.clone() };
                namespace.apply(Deployment { metadata: described(STARTED, Timestamp::now().to_string()), spec: paused, status: None }).await?
            }
        };
        let owner = owner.owner_ref(&()).unwrap_or_default();
        for secret in secrets {
            namespace.apply_dependent(secret, &owner).await?;
        }
        if let Some(listener) = listener {
            namespace.apply_dependent(self.service(listener), &owner).await?;
        }
        namespace.apply_dependent(self.disruption_budget(), &owner).await?;
        namespace.apply(Deployment { metadata: described(Applied::ANNOTATION, json!(applied).to_string()), ..deployment.clone() }).await.map(drop)
    }

    pub async fn resize(&self, copies: u16) -> Result<(), KubernetesError> {
        let current = self.current().await?.ok_or_else(|| self.absent())?;
        let annotations = completion(&current).into_iter().collect::<BTreeMap<_, _>>();
        let params = PatchParams { field_manager: Some(self.namespace.owner.field_manager()), ..PatchParams::default() };
        let change = json!({ "metadata": { "annotations": annotations, "uid": current.uid() }, "spec": { "progressDeadlineSeconds": progress_deadline(copies), "replicas": copies } });
        Ok(self.namespace.objects::<Deployment>().patch(&self.name, &params, &Patch::Merge(change)).await.map(drop)?)
    }

    async fn current(&self) -> Result<Option<Deployment>, KubernetesError> {
        let current = self.namespace.owned::<Deployment>(&self.name).await?;
        let leaving = current.as_ref().filter(|current| current.metadata.deletion_timestamp.is_some()).map(remainder);
        leaving.map_or(Ok(current), |obstacle| Err(KubernetesError::Pending { object: self.object(), obstacle }))
    }

    pub(crate) async fn strategy(&self, template: &PodTemplateSpec) -> Result<DeploymentStrategy, KubernetesError> {
        let pod = template.spec.clone().unwrap_or_default();
        let is_exclusive = match self.modes(&pod).await {
            Err(failure) if failure.kind() == ErrorKind::PermissionDenied => claims(&pod).next().is_some(),
            modes => modes?.into_values().any(|mode| !mode.is_some_and(AccessMode::is_shared)),
        };
        let recreates = is_exclusive || takes_gpus(&pod);
        let rolling_update = (!recreates).then_some(RollingUpdateDeployment { max_surge: Some(IntOrString::Int(1)), max_unavailable: Some(IntOrString::Int(0)) });
        Ok(DeploymentStrategy { rolling_update, type_: Some(if recreates { "Recreate" } else { "RollingUpdate" }.to_owned()) })
    }

    // --- [STANDING]

    pub async fn progress(&self) -> Result<Progress, KubernetesError> { Ok(self.observation().await?.ok_or_else(|| self.absent())?.progress(self)) }

    pub async fn is_ready(&self, until: Option<Timestamp>) -> Result<bool, KubernetesError> {
        match self.progress().await? {
            Progress::Ready => Ok(true),
            Progress::Pending(_) if until.is_none_or(|until| Timestamp::now() < until) => Ok(false),
            Progress::Pending(obstacle) | Progress::Failed(obstacle) => Err(KubernetesError::RolloutFailed { object: self.object(), obstacle }),
        }
    }

    pub async fn runs(&self, workload: &Workload) -> Result<bool, KubernetesError> {
        let current = self.namespace.owned::<Deployment>(&self.name).await?;
        Ok(current.as_ref().and_then(Applied::read).is_some_and(|applied| applied.workload == workload.digest()))
    }

    pub async fn observe(&self) -> Result<Option<Rollout>, KubernetesError> { Ok(self.observation().await?.map(|observation| observation.rollout(self))) }

    async fn observation(&self) -> Result<Option<Observation>, KubernetesError> {
        let (namespace, asked) = (&self.namespace, Timestamp::now());
        let Some(deployment) = namespace.owned::<Deployment>(&self.name).await? else { return Ok(None) };
        let (pods, warnings) = join(namespace.list::<Pod>(&self.selector()), namespace.warnings()).await;
        Ok(Some(Observation { deployment, pods: pods?, warnings: warnings?, at: namespace.cluster.server_time(asked) }))
    }

    fn object(&self) -> ObjectName { ObjectName::of::<Deployment>(&self.name) }

    fn absent(&self) -> KubernetesError { KubernetesError::Absent { object: self.object() } }
}

fn remainder(deployment: &Deployment) -> Obstacle {
    let status = deployment.status.as_ref();
    let counts = [status.and_then(|status| status.replicas), status.and_then(|status| status.terminating_replicas)];
    Obstacle::Ending(counts.into_iter().flatten().map(i32::unsigned_abs).sum())
}

// --- [ADDRESSES]

impl Version {
    pub async fn backends(&self) -> Result<Option<Backends>, KubernetesError> {
        let (service, hosts) = join(self.namespace.owned::<Service>(&self.name), self.hosts()).await;
        let (Some(service), hosts) = (service?, hosts?) else { return Ok(None) };
        let ServiceSpec { cluster_ips, ports, .. } = service.spec.unwrap_or_default();
        let port = ports.into_iter().flatten().next().unwrap_or_default();
        let own = cluster_ips.iter().flatten().map(|ip| address::<Service>(&self.name, ip)).collect::<Result<BTreeSet<_>, _>>()?;
        let is_answered = |host: &IpAddr| own.iter().any(|ip| ip.is_ipv4() == host.is_ipv4());
        let socket = |address: &IpAddr, port: Option<i32>| Some(SocketAddr::new(*address, u16::try_from(port?).ok()?));
        let nodes = hosts.into_iter().map(|(node, addresses)| (node, addresses.iter().filter(|host| is_answered(host)).filter_map(|host| socket(host, port.node_port)).collect::<BTreeSet<_>>()));
        Ok(Some(Backends { cluster: own.iter().filter_map(|ip| socket(ip, Some(port.port))).collect(), nodes: nodes.filter(|(_, sockets)| !sockets.is_empty()).collect() }))
    }

    pub async fn node_ports(&self) -> Result<BTreeMap<NonZero<u16>, NonZero<u16>>, KubernetesError> {
        let service = self.namespace.owned::<Service>(&self.name).await?;
        let number = |port: i32| NonZero::new(u16::try_from(port).ok()?);
        Ok(service.and_then(|service| service.spec?.ports).into_iter().flatten().filter_map(|port| Some((number(port.port)?, number(port.node_port?)?))).collect())
    }

    async fn hosts(&self) -> Result<BTreeMap<String, BTreeSet<IpAddr>>, KubernetesError> {
        match self.namespace.cluster.nodes().await {
            Err(failure) if failure.kind() == ErrorKind::PermissionDenied => {
                let pods = self.namespace.list::<Pod>(&self.selector()).await?;
                let ready = pods.iter().filter(|pod| pod.metadata.deletion_timestamp.is_none() && Obstacle::of(pod, &[]).is_none());
                let hosts = ready.flat_map(|pod| {
                    let node = pod.spec.as_ref().and_then(|spec| spec.node_name.as_deref()).unwrap_or_default();
                    pod.status.iter().flat_map(|status| status.host_ips.iter().flatten()).map(move |host| Ok((node.to_owned(), address::<Pod>(&pod.name_any(), &host.ip)?)))
                });
                hosts.process_results(|hosts| hosts.into_grouping_map().collect::<BTreeSet<_>>().into_iter().collect())
            }
            nodes => {
                let (staying, leaving) = nodes?.into_iter().filter(|node| node.readiness == Readiness::Ready).partition::<Vec<_>, _>(|node| node.is_schedulable);
                let nodes = if staying.is_empty() { leaving } else { staying };
                Ok(nodes.into_iter().map(|node| (node.name, node.internal_addresses.into_iter().collect())).collect())
            }
        }
    }
}

fn address<K: Object>(object: &str, ip: &str) -> Result<IpAddr, KubernetesError> { ip.parse().map_err(|source| KubernetesError::Address { object: ObjectName::of::<K>(object), source }) }
