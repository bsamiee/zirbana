use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::ops::ControlFlow;
use core::str::FromStr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join;
use itertools::{Itertools, chain};
use jiff::Timestamp;
use k8s_openapi::api::apps::v1::{Deployment, DeploymentSpec, DeploymentStrategy, RollingUpdateDeployment};
use k8s_openapi::api::core::v1::{Event, Pod, PodTemplateSpec, Service, ServicePort, ServiceSpec};
use k8s_openapi::api::policy::v1::{PodDisruptionBudget, PodDisruptionBudgetSpec};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::api::{DeleteParams, ObjectMeta, Patch, PatchParams, Preconditions};
use kube::core::Selector;
use kube::{Resource, ResourceExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::Instant;

use crate::claims::AccessMode;
use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};
use crate::nodes::Readiness;
use crate::objects::{observing, until};
use crate::pods::{Obstacle, Reading, instant};
use crate::program::{Listener, Program, Workload, claims, seconds, takes_gpus};

// --- [VALUES] --------------------------------------------------------------------------

const COMPLETED: &str = concat!(env!("CARGO_PKG_NAME"), "/completed");
const READY_WITHIN: &str = concat!(env!("CARGO_PKG_NAME"), "/ready-within");
const STARTED: &str = concat!(env!("CARGO_PKG_NAME"), "/started");
const WORKLOAD: &str = concat!(env!("CARGO_PKG_NAME"), "/workload");

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VERSIONS]

#[derive(Debug, Clone)]
pub struct Version {
    pub mut(self) namespace: Namespace,
    pub mut(self) program: String,
    pub mut(self) id: String,
    pub mut(self) name: String,
}

impl Version {
    pub const PROGRAM: &str = "app.kubernetes.io/name";
    const ID: &str = "app.kubernetes.io/version";

    pub fn labels(&self) -> BTreeMap<String, String> {
        let own = [(Self::PROGRAM, &self.program), (Self::ID, &self.id)].map(|(key, value)| (key.to_owned(), value.clone()));
        self.namespace.owner.labels().into_iter().chain(own).collect()
    }

    pub fn workload(&self, program: &Program) -> Workload { program.workload(&self.name, &self.labels()) }

    pub async fn apply(&self, workload: Workload, copies: u16) -> Result<(), KubernetesError> {
        let (namespace, current) = (&self.namespace, self.current().await?);
        let facts = completion(current.as_ref());
        let started = iter::chain(facts.clone(), [(STARTED.to_owned(), namespace.cluster.server_time(Timestamp::now()).to_string())]).collect();
        let limit = workload.ready_within.map(|limit| (READY_WITHIN.to_owned(), seconds(limit).to_string()));
        let applied = chain!(facts, [(WORKLOAD.to_owned(), workload.digest())], limit).collect();
        let annotated = |annotations: BTreeMap<String, String>| ObjectMeta { annotations: Some(annotations), ..self.metadata() };

        let Workload { template, secrets, listener, min_ready, .. } = workload;
        let strategy = self.strategy(&template).await?;
        let Deployment { spec, .. } = self.deployment(template, copies, min_ready, strategy);
        let owner = match current.filter(|current| !is_paused(current)) {
            Some(current) => current,
            None => namespace.apply(Deployment { metadata: annotated(started), spec: DeploymentSpec { paused: Some(true), ..spec.clone() }, status: None }).await?,
        };
        let owner = owner.owner_ref(&()).unwrap_or_default();
        namespace.supply(&owner, secrets).await?;
        namespace.supply(&owner, listener.map(|listener| self.service(listener))).await?;
        namespace.supply(&owner, [self.disruption_budget()]).await?;
        namespace.apply(Deployment { metadata: annotated(applied), spec, status: None }).await.map(drop)
    }

    pub async fn resize(&self, copies: u16) -> Result<(), KubernetesError> {
        let current = self.current().await?.ok_or_else(|| self.absent())?;
        if current.spec.replicas == Some(copies.into()) {
            return Ok(());
        }
        let params = PatchParams { field_manager: Some(self.namespace.owner.field_manager()), ..PatchParams::default() };
        let change = json!({ "metadata": { "annotations": completion(Some(&current)), "uid": current.uid() }, "spec": { "progressDeadlineSeconds": progress_deadline(copies), "replicas": copies } });
        Ok(self.namespace.objects::<Deployment>().patch(&self.name, &params, &Patch::Merge(change)).await.map(drop)?)
    }

    pub async fn wait_ready(&self, deadline: Instant) -> Result<(), KubernetesError> {
        let states = observing(self.namespace.objects::<Deployment>(), &self.name, || self.progress());
        until(self.object(), deadline, states, |progress| match progress {
            Progress::Ready => ControlFlow::Break(Ok(())),
            Progress::Pending(obstacle) => ControlFlow::Continue(obstacle),
            Progress::Failed(obstacle) => ControlFlow::Break(Err(KubernetesError::RolloutFailed { object: self.object(), obstacle })),
        })
        .await
    }

    pub async fn observe(&self) -> Result<Option<Rollout>, KubernetesError> { Ok(self.namespace.rollouts(&self.selector()).await?.pop()) }

    pub async fn progress(&self) -> Result<Progress, KubernetesError> { Ok(self.observe().await?.ok_or_else(|| self.absent())?.progress) }

    pub async fn is_ready(&self, until: Option<Timestamp>) -> Result<bool, KubernetesError> {
        match self.progress().await? {
            Progress::Ready => Ok(true),
            Progress::Pending(_) if until.is_none_or(|until| Timestamp::now() < until) => Ok(false),
            Progress::Pending(obstacle) | Progress::Failed(obstacle) => Err(KubernetesError::RolloutFailed { object: self.object(), obstacle }),
        }
    }

    pub async fn backends(&self) -> Result<Backends, KubernetesError> {
        let (service, hosts) = join(self.namespace.owned::<Service>(&self.name), self.hosts()).await;
        let service = service?.ok_or_else(|| KubernetesError::Absent { object: ObjectName::of::<Service>(&self.name) })?;
        let ServiceSpec { cluster_ips, ports, .. } = service.spec.unwrap_or_default();
        let port = ports.into_iter().flatten().next().unwrap_or_default();
        let own = cluster_ips.iter().flatten().filter_map(|ip| ip.parse::<IpAddr>().ok()).collect::<BTreeSet<_>>();
        let socket = |address: IpAddr, port: Option<i32>| Some(SocketAddr::new(address, u16::try_from(port?).ok()?));
        let answered = hosts?.into_iter().filter(|(_, host)| own.iter().any(|ip| ip.is_ipv4() == host.is_ipv4()));
        let nodes = answered.filter_map(|(node, host)| Some((node, socket(host, port.node_port)?))).into_grouping_map().collect::<BTreeSet<_>>();
        Ok(Backends { cluster: own.into_iter().filter_map(|ip| socket(ip, Some(port.port))).collect(), nodes: nodes.into_iter().collect() })
    }

    pub async fn node_ports(&self) -> Result<BTreeMap<NonZero<u16>, NonZero<u16>>, KubernetesError> {
        let service = self.namespace.owned::<Service>(&self.name).await?;
        let number = |port: i32| NonZero::new(u16::try_from(port).ok()?);
        Ok(service.and_then(|service| service.spec?.ports).into_iter().flatten().filter_map(|port| Some((number(port.port)?, number(port.node_port?)?))).collect())
    }

    pub async fn end(&self, deadline: Instant) -> Result<(), KubernetesError> {
        let Some(current) = self.namespace.owned::<Deployment>(&self.name).await? else { return Ok(()) };
        let params = DeleteParams::foreground().preconditions(Preconditions { resource_version: None, uid: current.uid() });
        self.namespace.objects::<Deployment>().delete_opt(&self.name, &params).await?;
        self.namespace.vacated(&self.name, deadline, remainder).await
    }

    fn selector(&self) -> String { self.labels().into_iter().collect::<Selector>().to_string() }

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

    pub(crate) fn service(&self, Listener { port, protocol, exposure, .. }: Listener) -> Service {
        let port = port.get().into();
        let port = ServicePort { app_protocol: protocol.stated(), port, protocol: Some("TCP".to_owned()), target_port: Some(IntOrString::Int(port)), ..ServicePort::default() };
        let spec =
            ServiceSpec { ip_family_policy: Some("PreferDualStack".to_owned()), ports: Some(vec![port]), selector: Some(self.labels()), type_: Some(exposure.to_string()), ..ServiceSpec::default() };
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

    fn metadata(&self) -> ObjectMeta { ObjectMeta { labels: Some(self.labels()), name: Some(self.name.clone()), ..ObjectMeta::default() } }
    fn selected(&self) -> LabelSelector { LabelSelector { match_expressions: None, match_labels: Some(self.labels()) } }
    fn object(&self) -> ObjectName { ObjectName::of::<Deployment>(&self.name) }
    fn absent(&self) -> KubernetesError { KubernetesError::Absent { object: self.object() } }

    async fn current(&self) -> Result<Option<Deployment>, KubernetesError> {
        let current = self.namespace.owned::<Deployment>(&self.name).await?;
        let leaving = current.as_ref().filter(|current| current.metadata.deletion_timestamp.is_some()).map(remainder);
        leaving.map_or(Ok(current), |obstacle| Err(KubernetesError::Pending { object: self.object(), obstacle }))
    }

    async fn hosts(&self) -> Result<Vec<(String, IpAddr)>, KubernetesError> {
        match self.namespace.cluster.nodes().await {
            Err(failure) => {
                failure.denied()?;
                let pods = self.namespace.list::<Pod>(Some(&self.selector())).await?;
                let hosts = pods.iter().map(Reading::from).filter(|pod| !pod.is_leaving && pod.is_ready()).flat_map(|Reading { object, node, .. }| {
                    let hosts = object.status.iter().flat_map(|status| status.host_ips.iter().flatten());
                    hosts.filter_map(move |host| Some((node?.to_owned(), host.ip.parse::<IpAddr>().ok()?)))
                });
                Ok(hosts.collect())
            }
            Ok(nodes) => {
                let leading = nodes.into_iter().filter(|node| node.readiness == Readiness::Ready).max_set_by_key(|node| node.is_schedulable);
                Ok(leading.into_iter().flat_map(|node| node.internal_addresses.into_iter().map(move |host| (node.name.clone(), host))).collect())
            }
        }
    }
}

// --- [ROLLOUTS]

#[derive(Debug, Clone)]
pub struct Rollout {
    pub version: Version,
    pub copies: u32,
    pub available: u32,
    pub pods: Vec<PodStatus>,
    pub progress: Progress,
    workload: Option<String>,
}

impl Rollout {
    pub fn runs(&self, workload: &Workload) -> bool { self.workload.as_ref() == Some(&workload.digest()) }

    fn new<'pod>(version: Version, deployment: &Deployment, pods: impl IntoIterator<Item = &'pod Pod>, warnings: &[Event], at: Timestamp) -> Self {
        let Deployment { metadata, spec, status } = deployment;
        let status = status.clone().unwrap_or_default();
        let [running, updated, available, terminating] =
            [status.replicas, status.updated_replicas, status.available_replicas, status.terminating_replicas].map(|count| count.unwrap_or_default().unsigned_abs());
        let (copies, is_leaving) = (spec.replicas.map_or(1, i32::unsigned_abs), metadata.deletion_timestamp.is_some());
        let min_ready = Duration::from_secs(spec.min_ready_seconds.map_or(0, |seconds| seconds.unsigned_abs().into()));
        let (ready_within, may_fail) = (fact(deployment, READY_WITHIN).map(Duration::from_secs), !is_leaving && !has_completed(deployment));
        let judge = |obstacle: Obstacle, since: Option<Timestamp>| if may_fail && obstacle.is_final(since, ready_within, at) { Progress::Failed(obstacle) } else { Progress::Pending(obstacle) };

        let pods = pods.into_iter().map(Reading::from).filter(|pod| pod.is_leaving || !pod.is_ended).map(|pod| {
            let is_proven = pod.served_for().is_some_and(|served| served >= min_ready);
            let progress = match pod.obstacle(warnings) {
                _ if pod.is_leaving => Progress::Pending(Obstacle::Ending(1)),
                Some((obstacle, since)) => judge(obstacle, since.filter(|_| !is_proven)),
                None => Progress::Ready,
            };
            let created = pod.object.metadata.creation_timestamp.as_ref().map_or(Timestamp::UNIX_EPOCH, instant);
            PodStatus { name: pod.object.name_any(), node: pod.node.map(str::to_owned), created, progress }
        });
        let pods = pods.sorted_by(|left, right| (left.created, &left.name).cmp(&(right.created, &right.name))).collect::<Vec<_>>();
        let leaving = pods.iter().map(|pod| u32::from(pod.is_ending())).sum::<u32>();
        let ending = leaving.max(terminating + if is_leaving { running } else { running.saturating_sub(copies) });

        let conditions = status.conditions.as_deref().unwrap_or_default();
        let refused = conditions.iter().filter(|_| running < copies).find(|condition| condition.type_.as_deref() == Some("ReplicaFailure") && condition.status.as_deref() == Some("True"));
        let refused = refused.map(|condition| judge(Obstacle::Refused(condition.message.clone().unwrap_or_default()), condition.last_transition_time.as_ref().map(instant)));
        let interrupted = is_paused(deployment).then(|| judge(Obstacle::Interrupted, fact(deployment, STARTED)));
        let ending = (ending > 0).then_some(Progress::Pending(Obstacle::Ending(ending)));
        let is_complete = [running, updated, available] == [copies; 3] && status.observed_generation >= metadata.generation && !is_leaving;
        let incomplete = (!is_complete).then_some(Progress::Pending(Obstacle::Starting));

        let own = pods.iter().filter(|pod| !pod.is_ending()).map(|pod| pod.progress.clone());
        let progress = chain!(own, refused, interrupted, ending, incomplete).min().unwrap_or(Progress::Ready);
        Self { version, copies, available, pods, progress, workload: fact(deployment, WORKLOAD) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PodStatus {
    pub name: String,
    pub node: Option<String>,
    #[schemars(with = "String")]
    pub created: Timestamp,
    pub progress: Progress,
}

impl PodStatus {
    pub const fn is_ending(&self) -> bool { matches!(self.progress, Progress::Pending(Obstacle::Ending(_))) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "PodProgress")]
pub enum Progress {
    #[display("it will not become ready: {_0}")]
    Failed(Obstacle),
    #[display("{_0}")]
    Pending(Obstacle),
    #[display("it is ready")]
    Ready,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Backends {
    pub cluster: BTreeSet<SocketAddr>,
    pub nodes: BTreeMap<String, BTreeSet<SocketAddr>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Namespace {
    pub fn version(&self, program: impl Into<String>, id: impl Into<String>) -> Version {
        let (program, id) = (program.into(), id.into());
        let name = format!("{program}-{id}");
        Version { namespace: self.clone(), program, id, name }
    }

    pub async fn versions(&self) -> Result<Vec<Rollout>, KubernetesError> { self.rollouts(Version::ID).await }

    async fn rollouts(&self, selection: &str) -> Result<Vec<Rollout>, KubernetesError> {
        let deployments = self.list::<Deployment>(Some(selection)).await?;
        let (pods, warnings, at) = self.pods(Some(selection)).await?;
        let rollouts = deployments.iter().filter_map(|deployment| {
            let [program, id] = [Version::PROGRAM, Version::ID].map(|label| deployment.labels().get(label));
            let version = self.version(program?, id?);
            let labels = version.labels();
            let own = pods.iter().filter(|pod| labels.iter().all(|label| pod.labels().get_key_value(label.0) == Some(label)));
            Some(Rollout::new(version, deployment, own, &warnings, at))
        });
        Ok(rollouts.collect())
    }
}

fn completion(deployment: Option<&Deployment>) -> BTreeMap<String, String> {
    deployment.filter(|deployment| has_completed(deployment)).map(|_| (COMPLETED.to_owned(), true.to_string())).into_iter().collect()
}

fn fact<T: FromStr>(deployment: &Deployment, name: &str) -> Option<T> { deployment.annotations().get(name)?.parse().ok() }
fn is_paused(deployment: &Deployment) -> bool { deployment.spec.paused == Some(true) }

fn has_completed(deployment: &Deployment) -> bool {
    let mut conditions = deployment.status.iter().flat_map(|status| status.conditions.iter().flatten());
    conditions.any(|condition| condition.reason.as_deref() == Some("NewReplicaSetAvailable")) || deployment.annotations().contains_key(COMPLETED)
}

const fn progress_deadline(copies: u16) -> i32 { if copies == 0 { i32::MAX } else { 600 } }

fn remainder(deployment: &Deployment) -> Obstacle { Obstacle::Ending(running(deployment)) }

pub(crate) fn running(deployment: &Deployment) -> u32 {
    let status = deployment.status.iter().flat_map(|status| [status.replicas, status.terminating_replicas]);
    status.flatten().map(i32::unsigned_abs).sum()
}
