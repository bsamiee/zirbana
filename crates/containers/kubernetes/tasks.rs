use core::ops::ControlFlow;
use core::pin::pin;
use core::{str::FromStr, time::Duration};
use std::io::ErrorKind;

use futures::{AsyncReadExt, Stream, TryFutureExt};
use jiff::Timestamp;
use k8s_openapi::api::core::v1::{Container, ContainerStateTerminated, Pod, PodCondition, PodSchedulingGate, PodSpec, PodTemplateSpec, Secret};
use kube::api::{DeleteParams, ListParams, LogParams, ObjectMeta, Patch, PatchParams, Preconditions};
use kube::core::Status;
use kube::runtime::WatchStreamExt;
use kube::runtime::watcher::{self, watch_object};
use kube::{Api, Resource, ResourceExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;
use zirbana_service_manager::supervision::Signal;

use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};
use crate::objects::{delete, each, observing, until};
use crate::pods::{Obstacle, Reading, instant};
use crate::program::{Program, Workload, seconds};

// --- [VALUES] --------------------------------------------------------------------------

const GATE: &str = concat!(env!("CARGO_PKG_NAME"), "/start");
const FINALIZER: &str = concat!(env!("CARGO_PKG_NAME"), "/outcome");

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
        attempt.ok_or_else(|| KubernetesError::Unreadable { value: text.to_owned(), expected: "task, which has the form `<pod>/<uid>`" })
    }
}

impl From<&Pod> for Attempt {
    fn from(pod: &Pod) -> Self { Self { name: pod.name_any(), uid: pod.uid().unwrap_or_default() } }
}

#[derive(Debug, Clone)]
pub struct Task {
    namespace: Namespace,
    pub mut(self) attempt: Attempt,
}

// --- [PROGRESS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Progress {
    #[display("it waits for its start")]
    Prepared,
    #[display("{_0}")]
    Pending(Obstacle),
    #[display("it will not start: {_0}")]
    Failed(Obstacle),
    #[display("it runs on node `{node}`")]
    Running { node: String, started: Timestamp },
    #[display("node `{node}` ends it")]
    Ending { node: String },
    #[display("node `{node}` has not reported its end")]
    Silent { node: String },
    #[display("{_0}")]
    Ended(Outcome<(), Obstacle>),
}

impl Progress {
    pub(crate) const fn is_waiting(&self) -> bool { matches!(self, Self::Prepared | Self::Pending(_) | Self::Failed(_)) }

    fn exited(pod: Reading<'_>) -> Option<Self> {
        let ended = pod.program?.state.as_ref()?.terminated.as_ref().filter(|ended| ended.container_id.is_some() && ended.reason.as_deref() != Some("Unknown"))?;
        let at = instant(ended.finished_at.as_ref()?);
        Some(Self::Ended(Outcome::Exited { exit: exit(pod, ended, at), at, output: () }))
    }
}

impl From<Reading<'_>> for Progress {
    fn from(pod: Reading<'_>) -> Self {
        let state = pod.program.and_then(|program| program.state.as_ref());
        let ended = state.and_then(|state| state.terminated.as_ref());
        let is_gated = pod.object.spec.iter().flat_map(|spec| spec.scheduling_gates.iter().flatten()).any(|gate| gate.name == GATE);
        let has_run = pod.program.is_some_and(|program| program.container_id.is_some() || program.last_state.as_ref().is_some_and(|state| state.terminated.is_some()));
        let is_unconfirmed = pod.node.is_some() && ended.is_none() && disruption(pod).is_some();
        let obstacle = || pod.delay(&[]).map_or(Obstacle::Starting, |delay| delay.obstacle);
        match (ended, pod.started(), pod.node) {
            (Some(ended), ..) if matches!(ended.reason.as_deref(), Some("StartError" | "ContainerCannotRun")) =>
                Self::Ended(Outcome::Refused(Obstacle::Container(ended.message.clone().unwrap_or_default()))),
            _ if let Some(exited) = Self::exited(pod).filter(|_| pod.is_over || !pod.is_ended) => exited,
            _ if pod.is_over && (has_run || is_unconfirmed) => Self::Ended(Outcome::Unknown),
            _ if pod.is_leaving && (pod.is_over || pod.node.is_none()) => Self::Ended(Outcome::Retired),
            _ if pod.is_over => Self::Ended(Outcome::Refused(pod.object.status.as_ref().and_then(|status| status.message.clone()).map_or_else(obstacle, Obstacle::Refused))),
            _ if is_gated => Self::Prepared,
            (.., Some(node)) if pod.is_leaving || pod.is_ended => Self::Ending { node: node.to_owned() },
            (_, Some(started), Some(node)) => Self::Running { node: node.to_owned(), started },
            _ => Self::Pending(obstacle()),
        }
    }
}

impl From<Progress> for Obstacle {
    fn from(progress: Progress) -> Self {
        match progress {
            Progress::Pending(obstacle) | Progress::Failed(obstacle) => obstacle,
            Progress::Prepared | Progress::Running { .. } | Progress::Ending { .. } | Progress::Silent { .. } | Progress::Ended(_) => Self::Waiting(progress.to_string()),
        }
    }
}

fn disruption(pod: Reading<'_>) -> Option<&PodCondition> { pod.condition("DisruptionTarget").filter(|condition| condition.status == "True") }

fn exit(pod: Reading<'_>, ended: &ContainerStateTerminated, finished: Timestamp) -> Exit {
    let has_preceded = |moment: Option<Timestamp>| moment.is_some_and(|moment| moment <= finished);
    let disruption = disruption(pod).filter(|condition| condition.last_transition_time.as_ref().is_none_or(|changed| instant(changed) <= finished));
    let cause = match (ended.reason.as_deref(), disruption) {
        (Some("OOMKilled"), _) => Some(ExitCause::OutOfMemory),
        _ if has_preceded(pod.expires()) => Some(ExitCause::TimeLimit),
        (_, Some(condition)) => Some(ExitCause::Runtime(format!("the cluster ended it: {}", condition.message.as_deref().unwrap_or_default()))),
        _ if has_preceded(pod.deleted()) => Some(ExitCause::Runtime("its pod was deleted".to_owned())),
        _ => (ended.exit_code == 128 + Signal::Kill as i32).then(|| ExitCause::Runtime("it was killed on its node, which gave no reason. Its memory may have run out".to_owned())),
    };
    Exit { status: ended.exit_code.cast_unsigned(), cause }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PREPARATION]

impl Namespace {
    pub fn task(&self, attempt: Attempt) -> Task { Task { namespace: self.clone(), attempt } }

    pub async fn tasks(&self) -> Result<Vec<(Task, Progress)>, KubernetesError> {
        let pods = self.objects::<Pod>().list(&ListParams::default().labels(&self.owner.to_string())).await?;
        let tasks = pods.iter().filter(|pod| pod.finalizers().iter().any(|finalizer| finalizer == FINALIZER));
        Ok(tasks.map(|pod| (self.task(pod.into()), Reading::from(pod).into())).collect())
    }

    pub async fn prepare_task(&self, Workload { name, template, secrets, .. }: Workload) -> Result<Task, KubernetesError> {
        let earlier = self.owned::<Pod>(&name).await?;
        let exists = |progress: Progress| KubernetesError::Exists { object: ObjectName::of::<Pod>(&name), reason: progress.to_string() };
        let begun = earlier.as_ref().map(|pod| Progress::from(Reading::from(pod))).filter(|progress| *progress != Progress::Prepared);
        begun.map_or(Ok(()), |progress| Err(exists(progress)))?;
        let pod = match (self.apply(gated(&name, template.clone(), Some(FINALIZER))).await, earlier) {
            (Err(failure), Some(earlier)) if failure.kind() == ErrorKind::InvalidInput => {
                let earlier = self.task((&earlier).into());
                earlier.withdraw().await?;
                let progress = earlier.progress().await?;
                (progress == Progress::Ended(Outcome::Retired)).ok_or_else(|| exists(progress))?;
                earlier.remove().await?;
                self.apply(gated(&name, template, Some(FINALIZER))).await?
            }
            (applied, _) => applied?,
        };
        self.supply(&pod, secrets).await
    }

    pub(crate) async fn supply(&self, pod: &Pod, secrets: Vec<Secret>) -> Result<Task, KubernetesError> {
        let owner = pod.owner_ref(&()).unwrap_or_default();
        each(secrets, |secret| self.apply_dependent(secret, &owner).map_ok(drop)).await?;
        Ok(self.task(pod.into()))
    }
}

pub(crate) fn gated(name: &str, PodTemplateSpec { metadata, spec }: PodTemplateSpec, finalizer: Option<&str>) -> Pod {
    let (metadata, spec) = (metadata.unwrap_or_default(), spec.unwrap_or_default());
    let without_rules = |container: Container| Container { restart_policy_rules: None, ..container };
    let once = |container: Container| Container { restart_policy: None, ..without_rules(container) };
    let gate = PodSchedulingGate { name: GATE.to_owned() };
    Pod {
        metadata: ObjectMeta { finalizers: Some(metadata.finalizers.into_iter().flatten().chain(finalizer.map(str::to_owned)).collect()), name: Some(name.to_owned()), ..metadata },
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
    pub async fn progress(&self) -> Result<Progress, KubernetesError> { Ok(self.observe().await?.1) }

    async fn observe(&self) -> Result<(Option<Pod>, Progress), KubernetesError> {
        let asked = Timestamp::now();
        let Some(pod) = self.pod().await? else { return Ok((None, Progress::Ended(Outcome::Unknown))) };
        let (reading, at) = (Reading::from(&pod), self.namespace.cluster.server_time(asked));
        let progress = match Progress::from(reading) {
            Progress::Pending(obstacle) => {
                let warnings = self.namespace.events(&format!("type=Warning,involvedObject.uid={}", self.attempt.uid)).await?;
                match reading.delay(&warnings) {
                    Some(delay) if delay.is_over(at) => Progress::Failed(delay.obstacle),
                    delay => Progress::Pending(delay.map_or(obstacle, |delay| delay.obstacle)),
                }
            }
            Progress::Running { node, .. } | Progress::Ending { node } if reading.is_silent(at) => Progress::exited(reading).unwrap_or(Progress::Silent { node }),
            progress @ (Progress::Prepared | Progress::Failed(_) | Progress::Running { .. } | Progress::Ending { .. } | Progress::Silent { .. } | Progress::Ended(_)) => progress,
        };
        Ok((Some(pod), progress))
    }

    pub(crate) async fn reach(&self, deadline: Instant, is_reached: impl Fn(&Progress) -> bool) -> Result<Progress, KubernetesError> {
        let observed = observing(self.changes(), || self.progress());
        until(self.object(), deadline, observed, |progress| if is_reached(&progress) { ControlFlow::Break(Ok(progress)) } else { ControlFlow::Continue(progress) }).await
    }

    pub async fn output(&self, lines: usize) -> Result<Option<String>, KubernetesError> {
        let Some(pod) = self.pod().await? else { return Ok(None) };
        let params = LogParams { container: Some(Program::CONTAINER.to_owned()), tail_lines: i64::try_from(lines).ok(), ..LogParams::default() };
        let mut output = Vec::new();
        let reading = async {
            let mut log = pin!(self.pods().log_stream(&self.attempt.name, &params).await?);
            log.read_to_end(&mut output).await.map_err(kube::Error::ReadEvents)
        };
        let read = reading.await;
        let message = Reading::from(&pod).program.and_then(|program| program.state.as_ref()?.terminated.as_ref()?.message.clone());
        match (read, message) {
            (Ok(_), _) => Ok(Some(String::from_utf8_lossy_owned(output))),
            (Err(_), Some(message)) => Ok(Some(message)),
            (Err(failure), None) => Err(failure.into()),
        }
    }

    async fn pod(&self) -> Result<Option<Pod>, KubernetesError> { Ok(self.pods().get_opt(&self.attempt.name).await?.filter(|pod| pod.metadata.uid.as_ref() == Some(&self.attempt.uid))) }

    fn changes(&self) -> impl Stream<Item = Result<Option<Pod>, watcher::Error>> + Send + use<> { watch_object(self.pods(), &self.attempt.name).default_backoff() }

    fn pods(&self) -> Api<Pod> { self.namespace.objects() }

    fn object(&self) -> ObjectName { ObjectName::of::<Pod>(&self.attempt.name) }
}

// --- [SUPERVISION]

impl Task {
    pub async fn supervise<E: From<KubernetesError>>(&self, deadline: Instant, limit: Option<Duration>, before_start: impl AsyncFnOnce() -> Result<Dispatch, E>) -> Result<Outcome<(), Obstacle>, E> {
        let (Some(pod), progress) = self.observe().await? else { return Ok(Outcome::Unknown) };
        let dispatch = if progress.is_waiting() { before_start().await? } else { Dispatch::Start };
        let latest = limit.and_then(|limit| deadline.checked_add(limit.saturating_add(Reading::from(&pod).silence())));
        let mut states = observing(self.changes(), || self.observe());
        let mut refusal = None;
        loop {
            let may_start = || dispatch == Dispatch::Start && Instant::now() < deadline;
            let bound = |pod: Option<&Pod>| Reading::from(pod?).bound(limit?);
            let (pod, progress) = until(self.object(), latest, states.as_mut(), |(pod, progress)| match progress {
                Progress::Pending(_) if may_start() => ControlFlow::Continue(progress),
                Progress::Running { .. } if bound(pod.as_ref()).is_none() => ControlFlow::Continue(progress),
                Progress::Ending { .. } => ControlFlow::Continue(progress),
                Progress::Prepared | Progress::Pending(_) | Progress::Failed(_) | Progress::Running { .. } | Progress::Silent { .. } | Progress::Ended(_) => ControlFlow::Break(Ok((pod, progress))),
            })
            .await?;
            let acted = match progress {
                Progress::Ended(Outcome::Retired) => break Ok(refusal.map_or(Outcome::Retired, Outcome::Refused)),
                Progress::Ended(outcome) => break Ok(outcome),
                Progress::Ending { .. } | Progress::Silent { .. } => break Err(KubernetesError::Pending { object: self.object(), obstacle: progress.into() }.into()),
                Progress::Running { .. } => self.revise(json!({ "activeDeadlineSeconds": bound(pod.as_ref()) })).await.or_else(|failure| (failure.kind() == ErrorKind::InvalidInput).ok_or(failure)),
                Progress::Prepared if may_start() => self.start(deadline, limit).await,
                Progress::Prepared | Progress::Pending(_) | Progress::Failed(_) => {
                    refusal = (dispatch == Dispatch::Start).then(|| progress.into());
                    self.withdraw().await
                }
            };
            acted.or_else(|failure| (failure.is_transient() || failure.kind() == ErrorKind::NotFound).ok_or(failure))?;
        }
    }

    pub async fn start(&self, deadline: Instant, limit: Option<Duration>) -> Result<(), KubernetesError> {
        let bound = limit.map(|limit| seconds(limit.saturating_add(deadline.saturating_duration_since(Instant::now()))));
        let gate = json!({ "$patch": "delete", "name": GATE });
        self.revise(json!({ "activeDeadlineSeconds": bound, "schedulingGates": [gate] })).await
    }

    pub async fn withdraw(&self) -> Result<(), KubernetesError> {
        loop {
            let Some(pod) = self.pod().await?.filter(|pod| Progress::from(Reading::from(pod)).is_waiting()) else { break Ok(()) };
            let preconditions = Preconditions { uid: pod.uid(), resource_version: pod.resource_version() };
            match self.pods().delete_opt(&self.attempt.name, &DeleteParams::default().preconditions(preconditions)).await {
                Err(kube::Error::Api(refusal)) if refusal.is_conflict() => (),
                withdrawn => break Ok(withdrawn.map(drop)?),
            }
        }
    }

    pub(crate) async fn stop(&self) -> Result<(), KubernetesError> { delete(&self.pods(), &self.attempt.name, &self.attempt.uid).await }

    pub async fn end(&self, deadline: Instant) -> Result<(), KubernetesError> {
        self.stop().await?;
        self.reach(deadline, |progress| matches!(progress, Progress::Ended(_))).await.map(drop)
    }

    async fn revise(&self, spec: Value) -> Result<(), KubernetesError> { self.patch(json!({ "metadata": { "uid": self.attempt.uid }, "spec": spec })).await }

    async fn patch(&self, change: Value) -> Result<(), KubernetesError> {
        let params = PatchParams { field_manager: Some(self.namespace.owner.field_manager()), ..PatchParams::default() };
        Ok(self.pods().patch(&self.attempt.name, &params, &Patch::Strategic(change)).await.map(drop)?)
    }
}

// --- [REMOVAL]

impl Task {
    pub async fn remove(self) -> Result<(), KubernetesError> {
        let Some(_) = self.pod().await? else { return Ok(()) };
        self.stop().await?;
        match self.patch(json!({ "metadata": { "uid": self.attempt.uid, "$deleteFromPrimitiveList/finalizers": [FINALIZER] } })).await {
            Err(failure) if failure.status().is_some_and(Status::is_not_found) => Ok(()),
            removed => removed,
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_service_manager::runs::{Dispatch, Exit, ExitCause, Outcome};
