use core::fmt;
use core::time::Duration;
use std::io::ErrorKind;

use itertools::Itertools;
use k8s_openapi::api::core::v1::{ContainerState, ContainerStateTerminated, ContainerStatus, Event, Pod};
use k8s_openapi::jiff::Timestamp;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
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

    #[must_use]
    pub const fn patience(&self) -> Option<Duration> {
        match self {
            Self::Refused(_) | Self::Container(_) | Self::Exited { .. } | Self::Interrupted => Some(Self::RETRY),
            Self::Unhealthy(_) | Self::Unschedulable(_) | Self::Ending(_) | Self::Waiting(_) | Self::Starting => None,
        }
    }

    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        match self {
            Self::Refused(_) => ErrorKind::PermissionDenied,
            Self::Container(_) | Self::Exited { .. } => ErrorKind::InvalidInput,
            Self::Unschedulable(_) => ErrorKind::ResourceBusy,
            Self::Interrupted | Self::Unhealthy(_) | Self::Ending(_) | Self::Waiting(_) | Self::Starting => ErrorKind::TimedOut,
        }
    }

    pub(crate) fn of(pod: &Pod, warnings: &[Event]) -> Option<Self> {
        let status = pod.status.as_ref();
        let condition = |kind: &str| status.and_then(|status| status.conditions.iter().flatten().find(|condition| condition.type_ == kind));
        let own = warnings.iter().filter(|event| event.involved_object.uid == pod.metadata.uid).sorted_by_key(|event| observed(event)).collect::<Vec<_>>();
        let probe = own.iter().rfind(|event| event.reason.as_deref() == Some("Unhealthy")).and_then(|event| event.message.as_deref());
        let containers = status.into_iter().flat_map(|status| status.init_container_statuses.iter().chain(&status.container_statuses).flatten());
        let container = containers.filter(|container| !container.ready).filter_map(|container| Self::of_container(container, probe)).min_by_key(Self::severity);
        let unscheduled = condition("PodScheduled").filter(|condition| condition.status == "False");
        let unscheduled = unscheduled.map(|condition| Self::Unschedulable(condition.message.clone().unwrap_or_default()));
        let is_ready = condition("Ready").is_some_and(|condition| condition.status == "True");
        let warning = || own.last().and_then(|event| event.message.clone()).map(Self::Waiting);
        (!is_ready).then(|| unscheduled.or(container).or_else(warning).unwrap_or(Self::Starting))
    }

    pub(crate) fn severity(&self) -> (Duration, bool) { (self.patience().unwrap_or(Duration::MAX), *self == Self::Starting) }

    fn of_container(ContainerStatus { state, last_state, .. }: &ContainerStatus, probe: Option<&str>) -> Option<Self> {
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn following(words: &str, text: Option<&str>) -> impl fmt::Display { fmt::from_fn(move |out| text.iter().try_for_each(|text| write!(out, "{words}{text}"))) }

pub(crate) fn is_ended(pod: &Pod) -> bool {
    let is_over = matches!(pod.status.as_ref().and_then(|status| status.phase.as_deref()), Some("Succeeded" | "Failed"));
    let once = pod.spec.as_ref().filter(|spec| spec.restart_policy.as_deref() == Some("Never"));
    let containers = || pod.status.iter().flat_map(|status| status.container_statuses.iter().flatten());
    let has_stopped = |container: &ContainerStatus| container.state.as_ref().is_some_and(|state| state.terminated.is_some());
    is_over || once.is_some_and(|spec| containers().count() == spec.containers.len()) && containers().all(has_stopped)
}

pub(crate) fn observed(event: &Event) -> Option<Timestamp> {
    let repeated = event.series.as_ref().and_then(|series| series.last_observed_time.as_ref());
    [event.last_timestamp.as_ref().map(|time| time.0), event.event_time.as_ref().map(|time| time.0), repeated.map(|time| time.0)].into_iter().flatten().max()
}
