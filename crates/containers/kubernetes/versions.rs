use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::ops::ControlFlow;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join;
use futures::{StreamExt, TryFutureExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use k8s_openapi::api::apps::v1::{Deployment, DeploymentSpec, DeploymentStrategy, RollingUpdateDeployment};
use k8s_openapi::api::core::v1::{Event, Pod, PodTemplateSpec, Service, ServicePort, ServiceSpec};
use k8s_openapi::api::policy::v1::{PodDisruptionBudget, PodDisruptionBudgetSpec};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::api::{DeleteParams, ObjectMeta, Patch, PatchParams, Preconditions};
use kube::core::Selector;
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Resource, ResourceExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::Instant;

use crate::claims::AccessMode;
use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};
use crate::nodes::Readiness;
use crate::objects::{each, observing, until};
use crate::pods::{Delay, Obstacle, Reading, instant};
use crate::program::{Exposure, Listener, Program, Workload, claims, seconds, takes_gpus};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Version {
    pub mut(self) namespace: Namespace,
    pub mut(self) program: String,
    pub mut(self) id: String,
    pub mut(self) name: String,
}

#[derive(Debug, Clone)]
pub struct Rollout {
    pub version: Version,
    pub copies: u32,
    pub available: u32,
    pub pods: Vec<PodStatus>,
    pub progress: Progress,
    applied: Option<Applied>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PodStatus {
    pub name: String,
    pub node: Option<String>,
    #[schemars(with = "String")]
    pub created: Timestamp,
    pub state: PodState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum PodState {
    #[display("it is ready")]
    Ready,
    #[display("{_0}")]
    Unready(Obstacle),
    #[display("it is ending")]
    Ending,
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
    fn new<'pod>(version: Version, deployment: &Deployment, pods: impl IntoIterator<Item = &'pod Pod>, warnings: &[Event], at: Timestamp) -> Self {
        let Deployment { metadata, spec, status } = deployment;
        let status = status.clone().unwrap_or_default();
        let [running, updated, available, terminating] =
            [status.replicas, status.updated_replicas, status.available_replicas, status.terminating_replicas].map(|count| count.unwrap_or_default().unsigned_abs());
        let (copies, is_leaving, applied) = (spec.replicas.map_or(1, i32::unsigned_abs), metadata.deletion_timestamp.is_some(), Applied::read(deployment));
        let min_ready = Duration::from_secs(spec.min_ready_seconds.map_or(0, |seconds| seconds.unsigned_abs().into()));
        let ready_within = applied.as_ref().and_then(|applied| applied.ready_within);

        let read = pods.into_iter().map(Reading::from).filter(|pod| pod.is_leaving || !pod.is_ended).map(|pod| {
            let delay = pod.delay(warnings).filter(|_| !pod.is_leaving);
            let state = match &delay {
                Some(delay) => PodState::Unready(delay.obstacle.clone()),
                None if pod.is_leaving => PodState::Ending,
                None => PodState::Ready,
            };
            let created = pod.object.metadata.creation_timestamp.as_ref().map_or(Timestamp::UNIX_EPOCH, instant);
            let is_proven = pod.served_for().is_some_and(|served| served >= min_ready);
            let delay = delay.map(|delay| Delay { limit: delay.limit.or(ready_within).filter(|_| !is_proven), ..delay });
            (PodStatus { name: pod.object.name_any(), node: pod.node.map(str::to_owned), created, state }, delay)
        });
        let (pods, delays): (Vec<_>, Vec<_>) = read.sorted_by(|(left, _), (right, _)| (left.created, &left.name).cmp(&(right.created, &right.name))).unzip();
        let leaving = pods.iter().map(|pod| u32::from(pod.state == PodState::Ending)).sum::<u32>();
        let ending = leaving.max(terminating + if is_leaving { running } else { running.saturating_sub(copies) });

        let conditions = status.conditions.as_deref().unwrap_or_default();
        let refused = conditions.iter().filter(|_| running < copies).find(|condition| condition.type_.as_deref() == Some("ReplicaFailure") && condition.status.as_deref() == Some("True"));
        let refused = refused.map(|condition| Delay::new(Obstacle::Refused(condition.message.clone().unwrap_or_default()), condition.last_transition_time.as_ref().map(instant)));
        let interrupted = is_paused(deployment).then(|| Delay::new(Obstacle::Interrupted, applied_at(deployment, &version.namespace.owner.field_manager())));
        let ending = (ending > 0).then(|| Delay::new(Obstacle::Ending(ending), None));
        let is_complete = [running, updated, available] == [copies; 3] && status.observed_generation >= metadata.generation && !is_leaving && interrupted.is_none() && ending.is_none();

        let delays = delays.into_iter().flatten().chain(refused).chain(interrupted).chain(ending).sorted_by_key(|delay| delay.obstacle.severity()).collect::<Vec<_>>();
        let failed = delays.iter().find(|delay| !is_leaving && !has_completed(deployment) && delay.is_over(at)).map(|delay| delay.obstacle.clone());
        let progress = match failed {
            _ if is_complete => Progress::Ready,
            Some(obstacle) => Progress::Failed(obstacle),
            None => Progress::Pending(delays.into_iter().next().map_or(Obstacle::Starting, |delay| delay.obstacle)),
        };
        Self { version, copies, available, pods, progress, applied }
    }

    pub fn runs(&self, workload: &Workload) -> bool { self.applied.as_ref().is_some_and(|applied| applied.workload == workload.digest()) }
}

// --- [APPLICATION]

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

fn applied_at(deployment: &Deployment, manager: &str) -> Option<Timestamp> {
    let entries = deployment.managed_fields().iter().filter(|entry| entry.manager.as_deref() == Some(manager) && entry.operation.as_deref() == Some("Apply"));
    entries.filter_map(|entry| entry.time.as_ref()).map(instant).max()
}

// --- [VERSIONS]

impl Version {
    pub const PROGRAM: &str = "app.kubernetes.io/name";
    const ID: &str = "app.kubernetes.io/version";

    pub fn labels(&self) -> BTreeMap<String, String> {
        let own = [(Self::PROGRAM, &self.program), (Self::ID, &self.id)].map(|(key, value)| (key.to_owned(), value.clone()));
        self.namespace.owner.labels().into_iter().chain(own).collect()
    }

    pub(crate) fn selector(&self) -> String { self.labels().into_iter().collect::<Selector>().to_string() }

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
    pub fn version(&self, program: impl Into<String>, id: impl Into<String>) -> Version {
        let (program, id) = (program.into(), id.into());
        let name = format!("{program}-{id}");
        Version { namespace: self.clone(), program, id, name }
    }

    pub async fn versions(&self) -> Result<Vec<Rollout>, KubernetesError> {
        let asked = Timestamp::now();
        let deployments = self.list::<Deployment>(Version::ID).await?;
        let (pods, warnings) = join(self.list::<Pod>(Version::ID), self.warnings()).await;
        let (pods, warnings) = (pods?, warnings?);
        let rollouts = deployments.into_iter().filter_map(|deployment| {
            let [program, id] = [Version::PROGRAM, Version::ID].map(|label| deployment.labels().get(label).cloned());
            let version = Version { namespace: self.clone(), program: program?, id: id?, name: deployment.name_any() };
            let labels = version.labels();
            let own = pods.iter().filter(|pod| labels.iter().all(|(label, value)| pod.labels().get(label) == Some(value)));
            Some(Rollout::new(version, &deployment, own, &warnings, self.cluster.server_time(asked)))
        });
        Ok(rollouts.collect())
    }

    async fn warnings(&self) -> Result<Vec<Event>, KubernetesError> { self.events("type=Warning,involvedObject.kind=Pod").await }
}

// --- [LIFECYCLE]

impl Version {
    pub async fn end(&self, deadline: Instant) -> Result<(), KubernetesError> {
        let Some(current) = self.namespace.owned::<Deployment>(&self.name).await? else { return Ok(()) };
        let params = DeleteParams::foreground().preconditions(Preconditions { resource_version: None, uid: current.uid() });
        self.namespace.objects::<Deployment>().delete_opt(&self.name, &params).await?;
        self.namespace.vacated(&self.name, deadline, remainder).await
    }

    pub async fn wait_ready(&self, deadline: Instant) -> Result<(), KubernetesError> {
        let config = watcher::Config::default().labels(&self.selector());
        let deployments = watcher(self.namespace.objects::<Deployment>(), config.clone()).default_backoff().map(drop);
        let pods = watcher(self.namespace.objects::<Pod>(), config).default_backoff().map(drop);
        let states = observing(stream::select(deployments, pods), || self.progress());
        until(self.object(), deadline, states, |progress| match progress {
            Progress::Ready => ControlFlow::Break(Ok(())),
            Progress::Pending(obstacle) => ControlFlow::Continue(obstacle),
            Progress::Failed(obstacle) => ControlFlow::Break(Err(KubernetesError::RolloutFailed { object: self.object(), obstacle })),
        })
        .await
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
        each(secrets, |secret| namespace.apply_dependent(secret, &owner).map_ok(drop)).await?;
        if let Some(listener) = listener {
            namespace.apply_dependent(self.service(listener), &owner).await?;
        }
        namespace.apply_dependent(self.disruption_budget(), &owner).await?;
        namespace.apply(Deployment { metadata: described(Applied::ANNOTATION, json!(applied).to_string()), ..deployment.clone() }).await.map(drop)
    }

    pub async fn resize(&self, copies: u16) -> Result<(), KubernetesError> {
        let current = self.current().await?.ok_or_else(|| self.absent())?;
        if current.spec.replicas == Some(copies.into()) {
            return Ok(());
        }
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
            Ok(modes) => modes.into_values().any(|mode| !mode.is_some_and(AccessMode::is_shared)),
            Err(failure) => failure.denied().map(|_| claims(&pod).next().is_some())?,
        };
        let recreates = is_exclusive || takes_gpus(&pod);
        let rolling_update = (!recreates).then_some(RollingUpdateDeployment { max_surge: Some(IntOrString::Int(1)), max_unavailable: Some(IntOrString::Int(0)) });
        Ok(DeploymentStrategy { rolling_update, type_: Some(if recreates { "Recreate" } else { "RollingUpdate" }.to_owned()) })
    }

    // --- [STANDING]

    pub async fn progress(&self) -> Result<Progress, KubernetesError> { Ok(self.observe().await?.ok_or_else(|| self.absent())?.progress) }

    pub async fn is_ready(&self, until: Option<Timestamp>) -> Result<bool, KubernetesError> {
        match self.progress().await? {
            Progress::Ready => Ok(true),
            Progress::Pending(_) if until.is_none_or(|until| Timestamp::now() < until) => Ok(false),
            Progress::Pending(obstacle) | Progress::Failed(obstacle) => Err(KubernetesError::RolloutFailed { object: self.object(), obstacle }),
        }
    }

    pub async fn observe(&self) -> Result<Option<Rollout>, KubernetesError> {
        let (namespace, asked) = (&self.namespace, Timestamp::now());
        let Some(deployment) = namespace.owned::<Deployment>(&self.name).await? else { return Ok(None) };
        let (pods, warnings) = join(namespace.list::<Pod>(&self.selector()), namespace.warnings()).await;
        Ok(Some(Rollout::new(self.clone(), &deployment, &pods?, &warnings?, namespace.cluster.server_time(asked))))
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
        let own = cluster_ips.iter().flatten().map(|ip| address(ip)).collect::<Result<BTreeSet<_>, _>>()?;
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
            Err(failure) => {
                failure.denied()?;
                let pods = self.namespace.list::<Pod>(&self.selector()).await?;
                let hosts = pods.iter().map(Reading::from).filter(|pod| !pod.is_leaving && pod.is_ready()).flat_map(|Reading { object, node, .. }| {
                    let hosts = object.status.iter().flat_map(|status| status.host_ips.iter().flatten());
                    hosts.map(move |host| Ok((node.unwrap_or_default().to_owned(), address(&host.ip)?)))
                });
                hosts.process_results(|hosts| hosts.into_grouping_map().collect::<BTreeSet<_>>().into_iter().collect())
            }
            Ok(nodes) => {
                let (staying, leaving) = nodes.into_iter().filter(|node| node.readiness == Readiness::Ready).partition::<Vec<_>, _>(|node| node.is_schedulable);
                let nodes = if staying.is_empty() { leaving } else { staying };
                Ok(nodes.into_iter().map(|node| (node.name, node.internal_addresses.into_iter().collect())).collect())
            }
        }
    }
}

fn address(ip: &str) -> Result<IpAddr, KubernetesError> { ip.parse().map_err(|_| KubernetesError::Unreadable { value: ip.to_owned(), expected: "IP address" }) }
