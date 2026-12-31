use core::fmt;
use core::time::Duration;
use std::io::ErrorKind;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use k8s_openapi::api::core::v1::{ContainerState, ContainerStateTerminated, ContainerStatus, Event, Pod, PodCondition};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kube::ResourceExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::program::{Program, seconds};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBSTACLES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "PodObstacle")]
pub enum Obstacle {
    #[display("the cluster refuses its pods: {_0}")]
    Refused(String),
    #[display("its container cannot start: {_0}")]
    Container(String),
    #[display("its program exited with {code}{}{}", following(": ", output.as_deref()), following(", after its probe failed: ", probe.as_deref()))]
    Exited { code: i32, output: Option<String>, probe: Option<String> },
    #[display("its start was interrupted before the cluster had all of it")]
    Interrupted,
    #[display("its probe fails: {_0}")]
    Unhealthy(String),
    #[display("no node fits: {_0}")]
    Unschedulable(String),
    #[display("{_0} of its copies still end")]
    Ending(u32),
    #[display("{_0}")]
    Waiting(String),
    #[display("it is still starting")]
    Starting,
}

impl From<String> for Obstacle {
    fn from(words: String) -> Self { Self::Waiting(words) }
}

impl Obstacle {
    const RETRY: Duration = Duration::from_secs(15);

    pub(crate) const fn patience(&self) -> Option<Duration> {
        match self {
            Self::Refused(_) | Self::Container(_) | Self::Exited { .. } | Self::Interrupted => Some(Self::RETRY),
            Self::Unhealthy(_) | Self::Unschedulable(_) | Self::Ending(_) | Self::Waiting(_) | Self::Starting => None,
        }
    }

    pub(crate) const fn kind(&self) -> ErrorKind {
        match self {
            Self::Refused(_) => ErrorKind::PermissionDenied,
            Self::Container(_) | Self::Exited { .. } => ErrorKind::InvalidInput,
            Self::Unschedulable(_) => ErrorKind::ResourceBusy,
            Self::Interrupted | Self::Unhealthy(_) | Self::Ending(_) | Self::Waiting(_) | Self::Starting => ErrorKind::TimedOut,
        }
    }

    pub(crate) fn severity(&self) -> (Duration, bool) { (self.patience().unwrap_or(Duration::MAX), *self == Self::Starting) }

    fn of(ContainerStatus { state, last_state, .. }: &ContainerStatus, probe: Option<&str>) -> Option<Self> {
        let exited = |ended: &ContainerStateTerminated| {
            let output = ended.message.as_deref().map(str::trim).filter(|output| !output.is_empty());
            Self::Exited { code: ended.exit_code, output: output.map(str::to_owned), probe: probe.map(str::to_owned) }
        };
        let ended = |state: Option<&ContainerState>| state.and_then(|state| state.terminated.as_ref()).map(exited);
        let state = state.as_ref();
        let Some(waiting) = state.and_then(|state| state.waiting.as_ref()) else { return ended(state).or_else(|| probe.map(str::to_owned).map(Self::Unhealthy)) };
        match waiting.reason.as_deref() {
            None | Some("ContainerCreating" | "PodInitializing") => None,
            Some("CrashLoopBackOff") => ended(last_state.as_ref()),
            Some(reason) => Some(Self::Container(waiting.message.clone().unwrap_or_else(|| reason.to_owned()))),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Delay {
    pub limit: Option<Duration>,
    pub obstacle: Obstacle,
    pub since: Option<Timestamp>,
}

impl Delay {
    pub(crate) const fn new(obstacle: Obstacle, since: Option<Timestamp>) -> Self { Self { limit: obstacle.patience(), obstacle, since } }

    pub(crate) fn is_over(&self, at: Timestamp) -> bool { has_lasted(self.since, self.limit, at) }
}

// --- [PODS]

#[derive(Debug, Clone, Copy)]
pub(crate) struct Reading<'pod> {
    pub object: &'pod Pod,
    pub program: Option<&'pod ContainerStatus>,
    pub node: Option<&'pod str>,
    pub is_leaving: bool,
    pub is_over: bool,
    pub is_ended: bool,
}

impl<'pod> From<&'pod Pod> for Reading<'pod> {
    fn from(pod: &'pod Pod) -> Self {
        let status = pod.status.as_ref();
        let containers = status.and_then(|status| status.container_statuses.as_deref()).unwrap_or_default();
        let is_over = matches!(status.and_then(|status| status.phase.as_deref()), Some("Succeeded" | "Failed"));
        let once = pod.spec.as_ref().filter(|spec| spec.restart_policy.as_deref() == Some("Never"));
        let has_stopped = |container: &ContainerStatus| container.state.as_ref().is_some_and(|state| state.terminated.is_some());
        Self {
            object: pod,
            program: containers.iter().find(|container| container.name == Program::CONTAINER),
            node: pod.spec.as_ref().and_then(|spec| spec.node_name.as_deref()),
            is_leaving: pod.metadata.deletion_timestamp.is_some(),
            is_over,
            is_ended: is_over || once.is_some_and(|spec| containers.len() == spec.containers.len()) && containers.iter().all(has_stopped),
        }
    }
}

impl<'pod> Reading<'pod> {
    pub(crate) fn condition(self, kind: &str) -> Option<&'pod PodCondition> { self.object.status.as_ref()?.conditions.iter().flatten().find(|condition| condition.type_ == kind) }

    pub(crate) fn is_ready(self) -> bool { self.condition("Ready").is_some_and(|condition| condition.status == "True") }

    pub(crate) fn started(self) -> Option<Timestamp> { self.program?.state.as_ref()?.running.as_ref()?.started_at.as_ref().map(instant) }

    pub(crate) fn served_for(self) -> Option<Duration> {
        let changed = self.condition("Ready")?.last_transition_time.as_ref()?;
        let runs = self.program.into_iter().flat_map(states).filter_map(|state| state.terminated.as_ref());
        let runs = runs.filter_map(|run| Duration::try_from(instant(run.finished_at.as_ref()?).duration_since(instant(run.started_at.as_ref()?))).ok());
        (changed > self.object.status.as_ref()?.start_time.as_ref()?).then(|| runs.max().unwrap_or_default())
    }

    pub(crate) fn delay(self, warnings: &[Event]) -> Option<Delay> {
        if self.is_ready() {
            return None;
        }
        let own = warnings.iter().filter(|event| event.involved_object.uid == self.object.metadata.uid).sorted_by_key(|event| observed(event)).collect::<Vec<_>>();
        let warned = |reason: &'static str| own.iter().filter(move |event| event.reason.as_deref() == Some(reason));
        let probe = warned("Unhealthy").next_back().and_then(|event| event.message.as_deref());
        let unscheduled = self.condition("PodScheduled").filter(|condition| condition.status == "False");
        let unscheduled = unscheduled.map(|condition| Obstacle::Unschedulable(condition.message.clone().unwrap_or_default()));
        let container = self.containers().filter(|container| !container.ready).filter_map(|container| Obstacle::of(container, probe)).min_by_key(Obstacle::severity);
        let warning = || own.last().and_then(|event| event.message.clone()).map(Obstacle::Waiting);
        let obstacle = unscheduled.or(container).or_else(warning).unwrap_or(Obstacle::Starting);

        let first = |reason: &'static str| warned(reason).filter_map(|event| event.metadata.creation_timestamp.as_ref()).map(instant).min();
        let since = match &obstacle {
            Obstacle::Container(_) => first("Failed").into_iter().chain(self.reported()).min(),
            Obstacle::Exited { .. } => first("BackOff").into_iter().chain(self.reported()).min(),
            Obstacle::Refused(_) | Obstacle::Interrupted | Obstacle::Unhealthy(_) | Obstacle::Unschedulable(_) | Obstacle::Ending(_) | Obstacle::Waiting(_) | Obstacle::Starting =>
                self.unready_since(),
        };
        Some(Delay::new(obstacle, since))
    }

    // --- [LIMITS]

    pub(crate) fn expires(self) -> Option<Timestamp> { after(self.object.status.as_ref()?.start_time.as_ref()?, self.object.spec.as_ref()?.active_deadline_seconds?) }

    pub(crate) fn deleted(self) -> Option<Timestamp> { after(self.object.metadata.deletion_timestamp.as_ref()?, -self.object.metadata.deletion_grace_period_seconds?) }

    pub(crate) fn silence(self) -> Duration {
        const NODE_MONITOR_GRACE_PERIOD: Duration = Duration::from_secs(50);
        let grace = self.object.spec.as_ref().and_then(|spec| u64::try_from(spec.termination_grace_period_seconds?).ok());
        grace.map_or_default(Duration::from_secs).saturating_add(NODE_MONITOR_GRACE_PERIOD)
    }

    pub(crate) fn is_silent(self, at: Timestamp) -> bool { has_lasted(self.deleted().into_iter().chain(self.expires()).min(), Some(self.silence()), at) }

    pub(crate) fn bound(self, limit: Duration) -> Option<i64> {
        let started = self.started()?;
        let accepted = self.object.status.as_ref()?.start_time.as_ref().map_or(started, instant);
        let waited = Duration::try_from(started.duration_since(accepted)).unwrap_or_default();
        let bound = i64::from(seconds(limit.saturating_add(waited))).saturating_add(1);
        self.object.spec.as_ref()?.active_deadline_seconds.is_none_or(|current| current > bound).then_some(bound)
    }

    // --- [CONTAINERS]

    fn containers(self) -> impl Iterator<Item = &'pod ContainerStatus> {
        self.object.status.iter().flat_map(|status| status.init_container_statuses.iter().chain(&status.container_statuses).flatten())
    }

    fn reported(self) -> Option<Timestamp> {
        const CONTAINERS: &str = "/f:status/f:containerStatuses";
        let entries = self.object.managed_fields().iter().filter(|entry| entry.fields_v1.as_ref().is_some_and(|fields| fields.0.pointer(CONTAINERS).is_some()));
        entries.filter_map(|entry| entry.time.as_ref()).map(instant).max()
    }

    fn unready_since(self) -> Option<Timestamp> {
        let started = self.started().filter(|_| self.program.is_some_and(|program| !program.ready))?;
        let changes = self.containers().flat_map(states).flat_map(|state| {
            let started = state.running.as_ref().and_then(|running| running.started_at.as_ref());
            started.into_iter().chain(state.terminated.as_ref().and_then(|ended| ended.finished_at.as_ref()))
        });
        let ran = changes.map(instant).max()?.duration_since(started);
        Some(self.reported().and_then(|reported| reported.checked_sub(ran).ok()).unwrap_or(started))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn following(words: &str, text: Option<&str>) -> impl fmt::Display { fmt::from_fn(move |out| text.iter().try_for_each(|text| write!(out, "{words}{text}"))) }

fn has_lasted(since: Option<Timestamp>, limit: Option<Duration>, at: Timestamp) -> bool {
    since.zip(limit).is_some_and(|(since, limit)| Duration::try_from(at.duration_since(since)).is_ok_and(|lasted| lasted > limit))
}

fn states(container: &ContainerStatus) -> impl Iterator<Item = &ContainerState> { container.state.iter().chain(&container.last_state) }

pub(crate) fn observed(event: &Event) -> Option<k8s_openapi::jiff::Timestamp> {
    let repeated = event.series.as_ref().and_then(|series| series.last_observed_time.as_ref());
    [event.last_timestamp.as_ref().map(|time| time.0), event.event_time.as_ref().map(|time| time.0), repeated.map(|time| time.0)].into_iter().flatten().max()
}

fn after(time: &Time, seconds: i64) -> Option<Timestamp> { instant(time).checked_add(SignedDuration::from_secs(seconds)).ok() }

pub(crate) fn instant(time: &Time) -> Timestamp { Timestamp::new(time.0.as_second(), time.0.subsec_nanosecond()).unwrap_or(Timestamp::UNIX_EPOCH) }
