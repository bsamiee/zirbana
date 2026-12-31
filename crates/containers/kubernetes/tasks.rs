use core::ops::ControlFlow;
use core::pin::pin;
use core::{mem, str::FromStr, time::Duration};
use std::io::ErrorKind;

use futures::AsyncReadExt;
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use k8s_openapi::api::core::v1::{
    Container, ContainerStateRunning, ContainerStateTerminated, ContainerStatus, Event, Pod, PodCondition, PodSchedulingGate, PodSpec, PodStatus, PodTemplateSpec, Secret,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kube::api::{DeleteParams, ListParams, LogParams, ObjectMeta, Patch, PatchParams, Preconditions};
use kube::core::Status;
use kube::runtime::WatchStreamExt;
use kube::runtime::watcher::watch_object;
use kube::{Api, Resource, ResourceExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};
use crate::objects::{instant, until};
use crate::obstacles::Obstacle;
use crate::program::{Workload, seconds};

// --- [VALUES] --------------------------------------------------------------------------

const GATE: &str = concat!(env!("CARGO_PKG_NAME"), "/start");
const FINALIZER: &str = concat!(env!("CARGO_PKG_NAME"), "/outcome");
const DEFAULT_CONTAINER: &str = "kubectl.kubernetes.io/default-container";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ATTEMPTS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[display("{name}/{uid}")]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub name: String,
    pub uid: String,
}

impl FromStr for Attempt {
    type Err = KubernetesError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let attempt = text.split_once('/').map(|(name, uid)| Self { name: name.to_owned(), uid: uid.to_owned() });
        attempt.ok_or_else(|| KubernetesError::Attempt { text: text.to_owned() })
    }
}

impl From<&Pod> for Attempt {
    fn from(pod: &Pod) -> Self { Self { name: pod.name_any(), uid: pod.uid().unwrap_or_default() } }
}

#[derive(Debug, Clone)]
pub struct Task {
    namespace: Namespace,
    attempt: Attempt,
}

// --- [PROGRESS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Progress {
    #[display("it waits for its start")]
    Prepared,
    #[display("{_0}")]
    Pending(Obstacle),
    #[display("it runs on node `{node}`")]
    Running { node: String, accepted: Timestamp, started: Timestamp },
    #[display("node `{node}` has not reported its end")]
    Ending { node: String },
    #[display("{_0}")]
    Ended(Outcome),
}

impl Progress {
    fn of(pod: &Pod, warnings: &[Event]) -> Self {
        let Pod { metadata, spec: Some(spec), status: Some(status) } = pod else { return Self::Pending(Obstacle::Starting) };
        let container = program(pod);
        let state = container.and_then(|container| container.state.as_ref());
        let ended = state.and_then(|state| state.terminated.as_ref());
        let is_withdrawn = metadata.deletion_timestamp.is_some();
        let is_gated = spec.scheduling_gates.iter().flatten().any(|gate| gate.name == GATE);
        let is_over = matches!(status.phase.as_deref(), Some("Succeeded" | "Failed"));
        let has_run = container.is_some_and(|ContainerStatus { container_id, last_state, .. }| container_id.is_some() || last_state.as_ref().is_some_and(|state| state.terminated.is_some()));
        let is_unconfirmed = spec.node_name.is_some() && ended.is_none() && disruption(status).is_some();
        match (ended, state.and_then(|state| state.running.as_ref()), &spec.node_name) {
            (Some(ended), ..) if matches!(ended.reason.as_deref(), Some("StartError" | "ContainerCannotRun")) =>
                Self::Ended(Outcome::Refused(Obstacle::Container(ended.message.clone().unwrap_or_default()))),
            (Some(ended @ ContainerStateTerminated { container_id: Some(_), finished_at: Some(finished), .. }), ..) if ended.reason.as_deref() != Some("Unknown") =>
                Self::Ended(Outcome::Exited(Exit::of(metadata, spec, status, ended, finished))),
            _ if is_over && (has_run || is_unconfirmed) => Self::Ended(Outcome::Unknown),
            _ if is_withdrawn && (is_over || spec.node_name.is_none()) => Self::Ended(Outcome::Retired),
            _ if is_over => Self::Ended(Outcome::Refused(status.message.clone().map(Obstacle::Refused).or_else(|| Obstacle::of(pod, warnings)).unwrap_or(Obstacle::Starting))),
            _ if is_gated => Self::Prepared,
            (.., Some(node)) if is_withdrawn => Self::Ending { node: node.clone() },
            (_, Some(ContainerStateRunning { started_at: Some(started) }), Some(node)) =>
                Self::Running { node: node.clone(), accepted: instant(status.start_time.as_ref().unwrap_or(started)), started: instant(started) },
            _ => Self::Pending(Obstacle::of(pod, warnings).unwrap_or(Obstacle::Starting)),
        }
    }

    fn is_same_stage(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Pending(obstacle), Self::Pending(other)) => mem::discriminant(obstacle) == mem::discriminant(other),
            _ => mem::discriminant(self) == mem::discriminant(other),
        }
    }
}

fn program(pod: &Pod) -> Option<&ContainerStatus> {
    let name = pod.annotations().get(DEFAULT_CONTAINER);
    pod.status.iter().flat_map(|status| status.container_statuses.iter().flatten()).find(|container| Some(&container.name) == name)
}

fn disruption(status: &PodStatus) -> Option<&PodCondition> { status.conditions.iter().flatten().find(|condition| condition.type_ == "DisruptionTarget" && condition.status == "True") }

// --- [OUTCOMES]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Outcome {
    #[display("its program {_0}")]
    Exited(Exit),
    #[display("its program never ran: {_0}")]
    Refused(Obstacle),
    #[display("it was withdrawn before its program ran")]
    Retired,
    #[display("its program may have run, and nobody knows how it ended")]
    Unknown,
    #[display("nothing is left of it")]
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("exited with {status}{}", cause.iter().format_with("", |cause, write| write(&format_args!(", as {cause}"))))]
pub struct Exit {
    pub status: u32,
    pub cause: Option<ExitCause>,
    pub at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum ExitCause {
    #[display("it ran out of memory")]
    OutOfMemory,
    #[display("it passed its time limit")]
    TimeLimit,
    #[display("the cluster ended it: {_0}")]
    Disruption(String),
}

impl Exit {
    fn of(metadata: &ObjectMeta, spec: &PodSpec, status: &PodStatus, ended: &ContainerStateTerminated, finished: &Time) -> Self {
        let second = |time: &Time| time.0.as_second();
        let preceded = |cause: i64| cause <= second(finished);
        let deadline = status.start_time.as_ref().zip(spec.active_deadline_seconds).map(|(accepted, limit)| second(accepted).saturating_add(limit));
        let deletion = metadata.deletion_timestamp.as_ref().zip(metadata.deletion_grace_period_seconds).map(|(end, grace)| second(end) - grace);
        let disruption = disruption(status).filter(|condition| condition.last_transition_time.as_ref().map(second).is_none_or(preceded));
        let cause = match ended.reason.as_deref() {
            Some("OOMKilled") => Some(ExitCause::OutOfMemory),
            _ if deadline.is_some_and(preceded) => Some(ExitCause::TimeLimit),
            _ => {
                let words = disruption.map(|condition| condition.message.clone().unwrap_or_default());
                words.or_else(|| deletion.is_some_and(preceded).then(|| "its pod was deleted".to_owned())).map(ExitCause::Disruption)
            }
        };
        Self { status: ended.exit_code.cast_unsigned(), cause, at: instant(finished) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PREPARATION]

impl Namespace {
    pub fn task(&self, attempt: Attempt) -> Task { Task { namespace: self.clone(), attempt } }

    pub async fn tasks(&self) -> Result<Vec<(Task, Progress)>, KubernetesError> {
        let pods = self.objects::<Pod>().list(&ListParams::default().labels(&self.owner.to_string())).await?;
        let tasks = pods.iter().filter(|pod| pod.finalizers().iter().any(|finalizer| finalizer == FINALIZER));
        Ok(tasks.map(|pod| (self.task(pod.into()), Progress::of(pod, &[]))).collect())
    }

    pub async fn prepare_task(&self, name: &str, Workload { template, secrets, .. }: Workload) -> Result<Task, KubernetesError> {
        let earlier = self.owned::<Pod>(name).await?.map(|pod| self.task((&pod).into()));
        if let Some(earlier) = &earlier {
            earlier.require(|progress| *progress == Progress::Prepared).await?;
        }
        let pod = match (self.apply(gated(name, template.clone(), Some(FINALIZER))).await, earlier) {
            (Err(failure), Some(earlier)) if failure.kind() == ErrorKind::InvalidInput => {
                earlier.withdraw().await?;
                earlier.require(|progress| matches!(progress, Progress::Ended(Outcome::Retired | Outcome::Missing))).await?;
                earlier.remove().await?;
                self.apply(gated(name, template, Some(FINALIZER))).await?
            }
            (applied, _) => applied?,
        };
        self.supply(&pod, secrets).await
    }

    pub(crate) async fn supply(&self, pod: &Pod, secrets: Vec<Secret>) -> Result<Task, KubernetesError> {
        let owner = pod.owner_ref(&()).unwrap_or_default();
        let applied = join_all(secrets.into_iter().map(|secret| self.apply_dependent(secret, &owner))).await;
        applied.into_iter().try_for_each(|secret| secret.map(drop))?;
        Ok(self.task(pod.into()))
    }
}

pub(crate) fn gated(name: &str, PodTemplateSpec { metadata, spec }: PodTemplateSpec, finalizer: Option<&str>) -> Pod {
    let (metadata, spec) = (metadata.unwrap_or_default(), spec.unwrap_or_default());
    let program = spec.containers.first().map(|container| (DEFAULT_CONTAINER.to_owned(), container.name.clone()));
    let without_rules = |container: Container| Container { restart_policy_rules: None, ..container };
    let once = |container: Container| Container { restart_policy: None, ..without_rules(container) };
    let gate = PodSchedulingGate { name: GATE.to_owned() };
    Pod {
        metadata: ObjectMeta {
            annotations: Some(program.into_iter().chain(metadata.annotations.into_iter().flatten()).collect()),
            finalizers: Some(metadata.finalizers.into_iter().flatten().chain(finalizer.map(str::to_owned)).collect()),
            name: Some(name.to_owned()),
            ..metadata
        },
        spec: Some(PodSpec {
            active_deadline_seconds: None,
            containers: spec.containers.into_iter().map(once).collect(),
            init_containers: spec.init_containers.map(|containers| containers.into_iter().map(without_rules).collect()),
            restart_policy: Some("Never".to_owned()),
            scheduling_gates: Some(spec.scheduling_gates.into_iter().flatten().chain([gate]).collect()),
            ..spec
        }),
        status: None,
    }
}

// --- [OBSERVATION]

impl Task {
    pub const fn attempt(&self) -> &Attempt { &self.attempt }

    pub async fn progress(&self) -> Result<Progress, KubernetesError> {
        let pod = self.pod().await?;
        match (self.judge(pod.as_ref()), pod) {
            (Progress::Pending(Obstacle::Starting), Some(pod)) => {
                let warnings = self.namespace.events(&format!("type=Warning,involvedObject.uid={}", self.attempt.uid)).await?;
                Ok(Progress::of(&pod, &warnings))
            }
            (progress, _) => Ok(progress),
        }
    }

    pub(crate) async fn reach(&self, deadline: Instant, is_reached: impl Fn(&Progress) -> bool) -> Result<Progress, KubernetesError> {
        let states = watch_object(self.pods(), &self.attempt.name).default_backoff();
        let reached = until(ObjectName::of::<Pod>(&self.attempt.name), deadline, states, |pod: Option<Pod>| match self.judge(pod.as_ref()) {
            progress if is_reached(&progress) => ControlFlow::Break(Ok(progress)),
            Progress::Pending(obstacle) => ControlFlow::Continue(obstacle),
            progress => ControlFlow::Continue(progress.to_string().into()),
        });
        match reached.await {
            Err(KubernetesError::Pending { object, obstacle }) => {
                let obstacle = if let Progress::Pending(latest) = self.progress().await? { latest } else { obstacle };
                Err(KubernetesError::Pending { object, obstacle })
            }
            reached => reached,
        }
    }

    async fn require(&self, is_expected: impl Fn(&Progress) -> bool) -> Result<(), KubernetesError> {
        let progress = self.progress().await?;
        is_expected(&progress).then_some(()).ok_or_else(|| KubernetesError::Exists { object: ObjectName::of::<Pod>(&self.attempt.name), reason: progress.to_string() })
    }

    pub async fn output(&self, lines: usize) -> Result<Option<String>, KubernetesError> {
        let Some(pod) = self.pod().await? else { return Ok(None) };
        let program = program(&pod);
        let params = LogParams { container: pod.annotations().get(DEFAULT_CONTAINER).cloned(), tail_lines: i64::try_from(lines).ok(), ..LogParams::default() };
        let mut output = Vec::new();
        let reading = async {
            let mut log = pin!(self.pods().log_stream(&self.attempt.name, &params).await?);
            log.read_to_end(&mut output).await.map_err(kube::Error::ReadEvents)
        };
        let read = reading.await;
        let message = program.and_then(|program| program.state.as_ref()?.terminated.as_ref()?.message.clone());
        match (read, message) {
            (Ok(_), _) => Ok(Some(String::from_utf8_lossy_owned(output))),
            (Err(_), Some(message)) => Ok(Some(message)),
            (Err(failure), None) => Err(failure.into()),
        }
    }

    async fn pod(&self) -> Result<Option<Pod>, KubernetesError> { Ok(self.pods().get_opt(&self.attempt.name).await?.filter(|pod| self.is_own(pod))) }

    fn judge(&self, pod: Option<&Pod>) -> Progress { pod.filter(|pod| self.is_own(pod)).map_or(Progress::Ended(Outcome::Missing), |pod| Progress::of(pod, &[])) }

    fn is_own(&self, pod: &Pod) -> bool { pod.metadata.uid.as_ref() == Some(&self.attempt.uid) }

    fn pods(&self) -> Api<Pod> { self.namespace.objects() }
}

// --- [SUPERVISION]

impl Task {
    pub async fn supervise<E: From<KubernetesError>>(&self, deadline: Instant, limit: Option<Duration>, before_start: impl AsyncFnOnce() -> Result<Dispatch, E>) -> Result<Outcome, E> {
        const NODE_MONITOR_GRACE_PERIOD: Duration = Duration::from_secs(50);
        let pod = self.pod().await?;
        let progress = self.judge(pod.as_ref());
        if matches!(progress, Progress::Prepared | Progress::Pending(_)) {
            match before_start().await? {
                Dispatch::Start if progress == Progress::Prepared => {
                    if let Err(failure) = self.start(deadline, limit).await
                        && self.pod().await?.is_some()
                    {
                        return Err(failure.into());
                    }
                }
                Dispatch::Start => (),
                Dispatch::Retire => self.withdraw().await?,
            }
        }
        let grace = pod.and_then(|pod| u64::try_from(pod.spec?.termination_grace_period_seconds?).ok()).map_or_default(Duration::from_secs);
        Ok(Box::pin(self.follow(deadline, limit, grace.saturating_add(NODE_MONITOR_GRACE_PERIOD))).await?)
    }

    async fn follow(&self, deadline: Instant, limit: Option<Duration>, grace: Duration) -> Result<Outcome, KubernetesError> {
        let mut progress = self.progress().await?;
        loop {
            let until = match &progress {
                Progress::Prepared => Some(deadline),
                Progress::Pending(obstacle) => Some(obstacle.patience().map_or(deadline, |patience| deadline.min(Instant::now() + patience))),
                Progress::Running { accepted, started, .. } => {
                    OptionFuture::from(limit.map(|limit| self.bound(elapsed(*accepted, *started).saturating_add(limit)))).await.transpose()?;
                    limit.and_then(|limit| Instant::now().checked_add(limit.saturating_sub(elapsed(*started, Timestamp::now())).saturating_add(grace)))
                }
                Progress::Ending { .. } => Some(Instant::now() + grace),
                Progress::Ended(outcome) => break Ok(outcome.clone()),
            };
            progress = match (self.after(&progress, until).await, progress) {
                (Err(KubernetesError::Pending { .. }), Progress::Pending(obstacle)) => {
                    let obstacle = match self.progress().await? {
                        Progress::Pending(latest) => latest,
                        Progress::Prepared | Progress::Running { .. } | Progress::Ending { .. } | Progress::Ended(_) => obstacle,
                    };
                    self.withdraw().await?;
                    break Ok(match Box::pin(self.follow(deadline, limit, grace)).await? {
                        Outcome::Retired => Outcome::Refused(obstacle),
                        outcome => outcome,
                    });
                }
                (next, _) => next?,
            };
        }
    }

    async fn after(&self, current: &Progress, until: Option<Instant>) -> Result<Progress, KubernetesError> {
        let observe = |pod: Option<Pod>| {
            let next = self.judge(pod.as_ref());
            if next.is_same_stage(current) { ControlFlow::Continue(next.to_string()) } else { ControlFlow::Break(Ok(next)) }
        };
        self.namespace.settle(&self.attempt.name, until, observe).await
    }

    pub async fn start(&self, deadline: Instant, limit: Option<Duration>) -> Result<(), KubernetesError> {
        let bound = limit.map(|limit| seconds(limit.saturating_add(deadline.saturating_duration_since(Instant::now()))));
        let gate = json!({ "$patch": "delete", "name": GATE });
        self.revise(json!({ "metadata": { "uid": self.attempt.uid }, "spec": { "activeDeadlineSeconds": bound, "schedulingGates": [gate] } })).await
    }

    pub async fn enforce(&self, limit: Duration) -> Result<Progress, KubernetesError> {
        let progress = self.progress().await?;
        if let Progress::Running { accepted, started, .. } = &progress {
            self.bound(elapsed(*accepted, *started).saturating_add(limit)).await?;
        }
        Ok(progress)
    }

    async fn bound(&self, limit: Duration) -> Result<(), KubernetesError> {
        let limit = seconds(limit).saturating_add(1);
        match self.revise(json!({ "metadata": { "uid": self.attempt.uid }, "spec": { "activeDeadlineSeconds": limit } })).await {
            Err(failure) if matches!(failure.kind(), ErrorKind::InvalidInput | ErrorKind::NotFound) => Ok(()),
            bounded => bounded,
        }
    }

    pub async fn withdraw(&self) -> Result<(), KubernetesError> {
        loop {
            let Some(pod) = self.pod().await?.filter(|pod| matches!(Progress::of(pod, &[]), Progress::Prepared | Progress::Pending(_))) else { break Ok(()) };
            let preconditions = Preconditions { uid: pod.uid(), resource_version: pod.resource_version() };
            match self.pods().delete_opt(&self.attempt.name, &DeleteParams::default().preconditions(preconditions)).await {
                Err(kube::Error::Api(refusal)) if refusal.is_conflict() => (),
                withdrawn => break Ok(withdrawn.map(drop)?),
            }
        }
    }

    pub async fn stop(&self) -> Result<(), KubernetesError> { self.namespace.delete::<Pod>(&self.attempt.name, &self.attempt.uid).await }

    async fn revise(&self, change: Value) -> Result<(), KubernetesError> {
        let params = PatchParams { field_manager: Some(self.namespace.owner.field_manager()), ..PatchParams::default() };
        Ok(self.pods().patch(&self.attempt.name, &params, &Patch::Strategic(change)).await.map(drop)?)
    }
}

// --- [REMOVAL]

impl Task {
    pub async fn remove(self) -> Result<(), KubernetesError> {
        let Some(_) = self.pod().await? else { return Ok(()) };
        self.stop().await?;
        match self.revise(json!({ "metadata": { "uid": self.attempt.uid, "$deleteFromPrimitiveList/finalizers": [FINALIZER] } })).await {
            Err(failure) if failure.status().is_some_and(Status::is_not_found) => Ok(()),
            removed => removed,
        }
    }
}

fn elapsed(from: Timestamp, until: Timestamp) -> Duration { Duration::try_from(until.duration_since(from)).unwrap_or_default() }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_service_manager::supervision::Dispatch;
