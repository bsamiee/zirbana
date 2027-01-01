use core::future::ready;
use core::ops::ControlFlow;
use core::pin::Pin;
use core::{str::FromStr, time::Duration};
use std::io::ErrorKind;

use futures::future::OptionFuture;
use futures::{Stream, TryStreamExt};
use jiff::Timestamp;
use k8s_openapi::api::core::v1::{Container, Event, Pod, PodCondition, PodSchedulingGate, PodSpec, PodTemplateSpec};
use kube::api::{DeleteParams, ObjectMeta, Patch, PatchParams, Preconditions};
use kube::{Api, Resource, ResourceExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;
use zirbana_service_manager::supervision::Signal;

use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};
use crate::objects::{delete, observing, until};
use crate::pods::{Obstacle, Reading, instant};
use crate::program::{Program, Workload, seconds};
use crate::sessions::Selection;

// --- [VALUES] --------------------------------------------------------------------------

const GATE: &str = concat!(env!("CARGO_PKG_NAME"), "/start");
const FINALIZER: &str = concat!(env!("CARGO_PKG_NAME"), "/outcome");

// --- [TYPES] ---------------------------------------------------------------------------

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

impl Task {
    pub async fn progress(&self) -> Result<Progress, KubernetesError> { Ok(self.observe().await?.1) }

    pub async fn output(&self, lines: usize) -> Result<Option<String>, KubernetesError> {
        let Some(pod) = self.pod().await? else { return Ok(None) };
        let printed = self.namespace.pod_logs(&self.attempt.name, Selection { tail: Some(lines), .. }).try_filter(|printed| ready(printed.container == Program::CONTAINER));
        let printed = printed.map_ok(|printed| printed.line.bytes).try_concat().await.map(String::from_utf8_lossy_owned);
        let message = Reading::from(&pod).program.and_then(|program| program.state.as_ref()?.terminated.as_ref()?.message.clone());
        let message = message.filter(|_| printed.as_ref().map_or(true, String::is_empty));
        message.map_or(printed, Ok).map(Some)
    }

    pub async fn supervise<E: From<KubernetesError>>(&self, deadline: Instant, limit: Option<Duration>, before_start: impl AsyncFnOnce() -> Result<Dispatch, E>) -> Result<Outcome<(), Obstacle>, E> {
        let (Some(pod), progress) = self.observe().await? else { return Ok(Outcome::Unknown) };
        let dispatch = if progress.is_waiting() { before_start().await? } else { Dispatch::Start };
        let latest = limit.and_then(|limit| deadline.checked_add(limit.saturating_add(Reading::from(&pod).silence())));
        let may_start = || dispatch == Dispatch::Start && Instant::now() < deadline;
        let bound = |pod: Option<&Pod>| Reading::from(pod?).bound(limit?);
        let (mut states, mut refusal) = (self.states(), None);
        loop {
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
        while let (Some(pod), progress) = self.observe().await?
            && progress.is_waiting()
        {
            let preconditions = Preconditions { uid: pod.uid(), resource_version: pod.resource_version() };
            match self.pods().delete_opt(&self.attempt.name, &DeleteParams::default().preconditions(preconditions)).await {
                Err(kube::Error::Api(refusal)) if refusal.is_conflict() => (),
                withdrawn => return Ok(withdrawn.map(drop)?),
            }
        }
        Ok(())
    }

    pub async fn end(&self, deadline: Instant) -> Result<(), KubernetesError> {
        self.stop().await?;
        self.reach(deadline, |progress| matches!(progress, Progress::Ended(_))).await.map(drop)
    }

    pub async fn remove(self) -> Result<(), KubernetesError> {
        self.stop().await?;
        let removed = self.patch(json!({ "metadata": { "uid": self.attempt.uid, "$deleteFromPrimitiveList/finalizers": [FINALIZER] } })).await;
        removed.or_else(|failure| (failure.kind() == ErrorKind::NotFound).ok_or(failure))
    }

    pub(crate) async fn reach(&self, deadline: Instant, is_reached: impl Fn(&Progress) -> bool) -> Result<Progress, KubernetesError> {
        until(self.object(), deadline, self.states(), |(_, progress)| if is_reached(&progress) { ControlFlow::Break(Ok(progress)) } else { ControlFlow::Continue(progress) }).await
    }

    pub(crate) async fn stop(&self) -> Result<(), KubernetesError> { delete(&self.pods(), &self.attempt.name, &self.attempt.uid).await }

    fn states(&self) -> Pin<Box<impl Stream<Item = Result<(Option<Pod>, Progress), KubernetesError>>>> { observing(self.pods(), &self.attempt.name, || self.observe()) }
    fn pods(&self) -> Api<Pod> { self.namespace.objects() }
    fn object(&self) -> ObjectName { ObjectName::of::<Pod>(&self.attempt.name) }

    async fn pod(&self) -> Result<Option<Pod>, KubernetesError> { Ok(self.pods().get_opt(&self.attempt.name).await?.filter(|pod| pod.metadata.uid.as_ref() == Some(&self.attempt.uid))) }

    async fn observe(&self) -> Result<(Option<Pod>, Progress), KubernetesError> {
        let asked = Timestamp::now();
        let Some(pod) = self.pod().await? else { return Ok((None, Progress::Ended(Outcome::Unknown))) };
        let warnings = match Reading::from(&pod).started() {
            Some(_) => Vec::new(),
            None => self.namespace.events(&format!("type=Warning,involvedObject.uid={}", self.attempt.uid)).await?,
        };
        let progress = Progress::new((&pod).into(), &warnings, self.namespace.cluster.server_time(asked));
        Ok((Some(pod), progress))
    }

    async fn revise(&self, spec: Value) -> Result<(), KubernetesError> { self.patch(json!({ "metadata": { "uid": self.attempt.uid }, "spec": spec })).await }

    async fn patch(&self, change: Value) -> Result<(), KubernetesError> {
        let params = PatchParams { field_manager: Some(self.namespace.owner.field_manager()), ..PatchParams::default() };
        Ok(self.pods().patch(&self.attempt.name, &params, &Patch::Strategic(change)).await.map(drop)?)
    }
}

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
    fn new(pod: Reading<'_>, warnings: &[Event], at: Timestamp) -> Self {
        let state = pod.program.and_then(|program| program.state.as_ref());
        let ended = state.and_then(|state| state.terminated.as_ref());
        let is_gated = pod.object.spec.iter().flat_map(|spec| spec.scheduling_gates.iter().flatten()).any(|gate| gate.name == GATE);
        let has_run = pod.program.is_some_and(|program| program.container_id.is_some() || program.last_state.as_ref().is_some_and(|state| state.terminated.is_some()));
        let is_unconfirmed = pod.node.is_some() && ended.is_none() && disruption(pod).is_some();
        let (is_final, obstacle) = pod.obstacle(warnings).map_or((false, Obstacle::Starting), |(obstacle, since)| (obstacle.is_final(since, None, at), obstacle));
        match (ended, pod.started(), pod.node) {
            (Some(ended), ..) if matches!(ended.reason.as_deref(), Some("StartError" | "ContainerCannotRun")) =>
                Self::Ended(Outcome::Refused(Obstacle::Container(ended.message.clone().unwrap_or_default()))),
            _ if let Some(exited) = Self::exited(pod).filter(|_| pod.is_over || !pod.is_ended || pod.is_silent(at)) => exited,
            _ if pod.is_over && (has_run || is_unconfirmed) => Self::Ended(Outcome::Unknown),
            _ if pod.is_leaving && (pod.is_over || pod.node.is_none()) => Self::Ended(Outcome::Retired),
            _ if pod.is_over => Self::Ended(Outcome::Refused(pod.object.status.as_ref().and_then(|status| status.message.clone()).map_or(obstacle, Obstacle::Refused))),
            _ if is_gated => Self::Prepared,
            (_, started, Some(node)) if (pod.is_leaving || pod.is_ended || started.is_some()) && pod.is_silent(at) => Self::Silent { node: node.to_owned() },
            (.., Some(node)) if pod.is_leaving || pod.is_ended => Self::Ending { node: node.to_owned() },
            (_, Some(started), Some(node)) => Self::Running { node: node.to_owned(), started },
            _ if is_final => Self::Failed(obstacle),
            _ => Self::Pending(obstacle),
        }
    }

    pub(crate) const fn is_waiting(&self) -> bool { matches!(self, Self::Prepared | Self::Pending(_) | Self::Failed(_)) }

    fn exited(pod: Reading<'_>) -> Option<Self> {
        let ended = pod.program?.state.as_ref()?.terminated.as_ref().filter(|ended| ended.container_id.is_some() && ended.reason.as_deref() != Some("Unknown"))?;
        let at = instant(ended.finished_at.as_ref()?);
        let has_preceded = |moment: Option<Timestamp>| moment.is_some_and(|moment| moment <= at);
        let disruption = disruption(pod).filter(|condition| condition.last_transition_time.as_ref().is_none_or(|changed| instant(changed) <= at));
        let cause = match (ended.reason.as_deref(), disruption) {
            (Some("OOMKilled"), _) => Some(ExitCause::OutOfMemory),
            _ if has_preceded(pod.expires()) => Some(ExitCause::TimeLimit),
            (_, Some(condition)) => Some(ExitCause::Runtime(format!("the cluster ended it: {}", condition.message.as_deref().unwrap_or_default()))),
            _ if has_preceded(pod.deleted()) => Some(ExitCause::Runtime("its pod was deleted".to_owned())),
            _ => (ended.exit_code == 128 + Signal::Kill as i32).then(|| ExitCause::Runtime("it was killed on its node, which gave no reason. Its memory may have run out".to_owned())),
        };
        Some(Self::Ended(Outcome::Exited { exit: Exit { status: ended.exit_code.cast_unsigned(), cause }, at, output: () }))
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Namespace {
    pub fn task(&self, attempt: Attempt) -> Task { Task { namespace: self.clone(), attempt } }

    pub async fn tasks(&self) -> Result<Vec<(Task, Progress)>, KubernetesError> {
        let (pods, warnings, at) = self.pods(None).await?;
        let tasks = pods.iter().filter(|pod| pod.finalizers().iter().any(|finalizer| finalizer == FINALIZER));
        Ok(tasks.map(|pod| (self.task(pod.into()), Progress::new(pod.into(), &warnings, at))).collect())
    }

    pub async fn prepare_task(&self, Workload { name, template, secrets, .. }: Workload) -> Result<Task, KubernetesError> {
        let declared = gated(&name, template, Some(FINALIZER));
        let exists = |progress: Progress| KubernetesError::Exists { object: ObjectName::of::<Pod>(&name), reason: progress.to_string() };
        let earlier = self.owned::<Pod>(&name).await?.map(|pod| self.task((&pod).into()));
        let progress = OptionFuture::from(earlier.as_ref().map(Task::progress)).await.transpose()?;
        progress.filter(|progress| *progress != Progress::Prepared).map_or(Ok(()), |progress| Err(exists(progress)))?;
        let pod = match (self.apply(declared.clone()).await, earlier) {
            (Err(failure), Some(earlier)) if failure.kind() == ErrorKind::InvalidInput => {
                earlier.withdraw().await?;
                let progress = earlier.progress().await?;
                (progress == Progress::Ended(Outcome::Retired)).ok_or_else(|| exists(progress))?;
                earlier.remove().await?;
                self.apply(declared).await?
            }
            (applied, _) => applied?,
        };
        self.supply(&pod.owner_ref(&()).unwrap_or_default(), secrets).await?;
        Ok(self.task((&pod).into()))
    }
}

pub(crate) fn gated(name: &str, PodTemplateSpec { metadata, spec }: PodTemplateSpec, finalizer: Option<&str>) -> Pod {
    let (metadata, spec) = (metadata.unwrap_or_default(), spec.unwrap_or_default());
    let without_rules = |container: Container| Container { restart_policy_rules: None, ..container };
    let gate = PodSchedulingGate { name: GATE.to_owned() };
    Pod {
        metadata: ObjectMeta { finalizers: Some(metadata.finalizers.into_iter().flatten().chain(finalizer.map(str::to_owned)).collect()), name: Some(name.to_owned()), ..metadata },
        spec: Some(PodSpec {
            active_deadline_seconds: None,
            containers: spec.containers.into_iter().map(|container| Container { restart_policy: None, ..without_rules(container) }).collect(),
            init_containers: spec.init_containers.map(|containers| containers.into_iter().map(without_rules).collect()),
            restart_policy: Some("Never".to_owned()),
            scheduling_gates: Some(spec.scheduling_gates.into_iter().flatten().chain([gate]).collect()),
            ..spec
        }),
        status: None,
    }
}

fn disruption(pod: Reading<'_>) -> Option<&PodCondition> { pod.condition("DisruptionTarget").filter(|condition| condition.status == "True") }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_service_manager::runs::{Dispatch, Exit, ExitCause, Outcome};
