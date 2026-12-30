use core::error::Error;
use core::net::AddrParseError;
use std::io::{self, ErrorKind};

use itertools::Itertools;
use k8s_openapi::api::core::v1;
use kube::Resource;
use kube::config::KubeconfigError;
use kube::core::Status;
use kube::core::response::StatusDetails;
use kube::runtime::watcher;
use nonempty_collections::NEVec;
use tokio::time::error::Elapsed;
use zirbana_terminal::TerminalError;
use zirbana_terminal::process::ExitStatus;

use crate::obstacles::Obstacle;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{field} ({owner})")]
pub struct FieldConflict {
    pub field: String,
    pub owner: String,
}

impl FieldConflict {
    const REASON: &str = "FieldManagerConflict";

    fn read(details: &StatusDetails) -> Option<NEVec<Self>> {
        let causes = details.causes.iter().filter(|cause| cause.reason == Self::REASON);
        NEVec::try_from_vec(causes.map(|cause| Self { field: cause.field.clone(), owner: cause.message.clone() }).collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("{kind} `{name}`")]
pub struct ObjectName {
    pub kind: String,
    pub name: String,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum KubernetesError {
    #[error("could not read the kubeconfig")]
    Kubeconfig(#[from] KubeconfigError),
    #[error(transparent)]
    Status(Box<Status>),
    #[error(transparent)]
    Api(kube::Error),
    #[error("the cluster was asked to change nothing more")]
    Fenced(#[source] Box<dyn Error + Send + Sync>),
    #[error("{object} belongs to somebody else")]
    Foreign { object: ObjectName },
    #[error("others own fields of {object}: {}", fields.iter().format(", "))]
    Conflict { object: ObjectName, fields: NEVec<FieldConflict> },
    #[error("{object} was not ready in time: {obstacle}")]
    Pending { object: ObjectName, obstacle: Obstacle },
    #[error("{object} will not become ready: {obstacle}")]
    RolloutFailed { object: ObjectName, obstacle: Obstacle },
    #[error("the cluster does not let anybody watch this kind of object")]
    Watch(#[source] watcher::Error),
    #[error("could not read what container `{container}` of pod `{pod}` printed")]
    Log { pod: String, container: String, source: Box<Self> },
    #[error("pod `{pod}` could not run the command: {reason}")]
    Command { pod: String, reason: String },
    #[error("a command in pod `{pod}` {status}: {output}")]
    Failed { pod: String, status: ExitStatus, output: String },
    #[error("could not read the archive")]
    Archive(#[source] io::Error),
    #[error("`{name}` is no folder of its own in a claim, which has one visible name and no path")]
    Folder { name: String },
    #[error("a command in pod `{pod}` printed more than {limit} bytes")]
    OutputLimit { pod: String, limit: usize },
    #[error("lost the connection to pod `{pod}`")]
    Disconnected { pod: String, source: Option<Box<dyn Error + Send + Sync>> },
    #[error("{object} does not exist")]
    Absent { object: ObjectName },
    #[error("{object} exists already: {reason}")]
    Exists { object: ObjectName, reason: String },
    #[error("could not read an address of {object}")]
    Address { object: ObjectName, source: AddrParseError },
    #[error("`{text}` names no task, which has the form `<pod>/<uid>`")]
    Attempt { text: String },
    #[error("`{value}` is no quantity of a resource")]
    Quantity { value: String },
    #[error("{subject} did not end in time")]
    TimedOut { subject: String, source: Elapsed },
    #[error(transparent)]
    Terminal(#[from] TerminalError),
    #[error("service `{service}` is led by this field manager already, so nobody knows what it led to before")]
    Adopted { service: String },
    #[error("service `{service}` selects no pods, so it cannot be led by its selector")]
    Selectorless { service: String },
    #[error("{object} is no longer the one that was recorded")]
    Replaced { object: ObjectName },
    #[error("`{version}` does not answer where port {port} of service `{service}` leads")]
    Unanswered { service: String, version: String, port: i32 },
    #[error("service `{service}` needs exactly one port to lead to a program outside the cluster")]
    Ports { service: String },
    #[error("the cluster refused {object}: {reason}")]
    Refused { object: ObjectName, reason: String },
    #[error("others still use namespace `{namespace}`: {}", objects.iter().format(", "))]
    Shared { namespace: String, objects: NEVec<ObjectName> },
    #[error("namespace `{namespace}` still has data that would go with it: {}", claims.iter().format(", "))]
    Retained { namespace: String, claims: NEVec<ObjectName> },
    #[error("claim `{claim}` has {free} bytes free, and {needed} bytes are to stand beside its present files")]
    Room { claim: String, needed: u64, free: u64 },
    #[error("pods still hold claim `{claim}`: {}", pods.iter().format(", "))]
    InUse { claim: String, pods: NEVec<String> },
    #[error("`{value}` is no label value, which takes at most 63 letters, digits, `-`, `_` and `.` between letters or digits")]
    Label { value: String },
}

impl KubernetesError {
    pub(crate) fn conflicting(object: ObjectName, failure: kube::Error) -> Self {
        let failure = Self::from(failure);
        match failure.status().and_then(|status| FieldConflict::read(status.details.as_ref()?)) {
            Some(fields) => Self::Conflict { object, fields },
            None => failure,
        }
    }

    #[must_use]
    pub fn status(&self) -> Option<&Status> { if let Self::Status(status) = self { Some(status) } else { None } }

    #[must_use]
    pub fn is_transient(&self) -> bool { matches!(self.kind(), ErrorKind::ConnectionAborted | ErrorKind::ResourceBusy | ErrorKind::TimedOut | ErrorKind::Other) }

    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Failed { status: ExitStatus::Exited(129..) | ExitStatus::Signalled(_), .. }
            | Self::Disconnected { .. }
            | Self::Api(kube::Error::HyperError(_) | kube::Error::Service(_) | kube::Error::ReadEvents(_)) => ErrorKind::ConnectionAborted,
            Self::Kubeconfig(_)
            | Self::Label { .. }
            | Self::Folder { .. }
            | Self::Command { .. }
            | Self::Failed { .. }
            | Self::Selectorless { .. }
            | Self::Ports { .. }
            | Self::Unanswered { .. }
            | Self::Refused { .. } => ErrorKind::InvalidInput,
            Self::Room { .. } => ErrorKind::StorageFull,
            Self::Pending { obstacle, .. } => obstacle.kind(),
            Self::RolloutFailed { obstacle, .. } => match obstacle.kind() {
                ErrorKind::ResourceBusy | ErrorKind::TimedOut => ErrorKind::InvalidInput,
                kind => kind,
            },
            Self::Archive(source) => source.kind(),
            Self::Absent { .. } | Self::Replaced { .. } => ErrorKind::NotFound,
            Self::InUse { .. } => ErrorKind::ResourceBusy,
            Self::Address { .. } | Self::Attempt { .. } | Self::Quantity { .. } => ErrorKind::InvalidData,
            Self::Conflict { .. } | Self::Foreign { .. } | Self::Exists { .. } | Self::Adopted { .. } | Self::Shared { .. } | Self::Retained { .. } => ErrorKind::AlreadyExists,
            Self::Fenced(_) => ErrorKind::Interrupted,
            Self::TimedOut { .. } => ErrorKind::TimedOut,
            Self::Watch(_) => ErrorKind::Unsupported,
            Self::Log { source, .. } => source.kind(),
            Self::OutputLimit { .. } => ErrorKind::FileTooLarge,
            Self::Terminal(failure) => failure.source.kind(),
            Self::Status(status) => match status.code {
                401 | 403 => ErrorKind::PermissionDenied,
                404 => ErrorKind::NotFound,
                409 if status.is_already_exists() => ErrorKind::AlreadyExists,
                409 | 410 | 429 | 503 => ErrorKind::ResourceBusy,
                504 => ErrorKind::TimedOut,
                400..=499 => ErrorKind::InvalidInput,
                _ => ErrorKind::Other,
            },
            Self::Api(kube::Error::Auth(_)) => ErrorKind::PermissionDenied,
            Self::Api(_) => ErrorKind::Other,
        }
    }
}

impl From<kube::Error> for KubernetesError {
    fn from(failure: kube::Error) -> Self {
        match failure {
            kube::Error::Service(source) => source.downcast::<Self>().map_or_else(|source| Self::Api(kube::Error::Service(source)), |own| *own),
            kube::Error::Api(status) => match status.details.as_ref() {
                Some(details) if details.causes.iter().any(|cause| cause.field == "metadata.uid") => Self::Replaced { object: ObjectName { kind: details.kind.clone(), name: details.name.clone() } },
                Some(details) if status.is_not_found() && details.kind == v1::Namespace::plural(&()) => Self::Absent { object: ObjectName::of::<v1::Namespace>(&details.name) },
                Some(_) | None => Self::Status(status),
            },
            failure => Self::Api(failure),
        }
    }
}

impl From<watcher::Error> for KubernetesError {
    fn from(failure: watcher::Error) -> Self {
        match failure {
            watcher::Error::InitialListFailed(source) | watcher::Error::WatchStartFailed(source) | watcher::Error::WatchFailed(source) => source.into(),
            watcher::Error::WatchError(status) => kube::Error::Api(status).into(),
            failure @ watcher::Error::NoResourceVersion => Self::Watch(failure),
        }
    }
}
