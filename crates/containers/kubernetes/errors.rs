use core::error::Error;
use std::io::{self, ErrorKind};

use itertools::Itertools;
use k8s_openapi::api::core::v1;
use kube::Resource;
use kube::config::KubeconfigError;
use kube::core::Status;
use kube::runtime::watcher;
use nonempty_collections::NEVec;
use tokio::time::error::Elapsed;
use zirbana_terminal::TerminalError;
use zirbana_terminal::process::{CommandError, ExitStatus};

use crate::pods::Obstacle;

// --- [TYPES] ---------------------------------------------------------------------------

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
    #[error("{object} was not ready in time: {obstacle}")]
    Pending { object: ObjectName, obstacle: Obstacle },
    #[error("{object} will not become ready: {obstacle}")]
    RolloutFailed { object: ObjectName, obstacle: Obstacle },
    #[error("could not read what container `{container}` of pod `{pod}` printed")]
    Log { pod: String, container: String, source: Box<Self> },
    #[error("a command in pod `{pod}` failed")]
    Failed { pod: String, source: CommandError },
    #[error("could not pass on the input of a command")]
    Input(#[source] io::Error),
    #[error("lost the connection to pod `{pod}`")]
    Disconnected { pod: String, source: Option<Box<dyn Error + Send + Sync>> },
    #[error("{object} does not exist")]
    Absent { object: ObjectName },
    #[error("{object} exists already: {reason}")]
    Exists { object: ObjectName, reason: String },
    #[error("`{value}` is no {expected}")]
    Unreadable { value: String, expected: &'static str },
    #[error("{subject} did not end in time")]
    TimedOut { subject: String, source: Elapsed },
    #[error(transparent)]
    Terminal(#[from] TerminalError),
    #[error("{object} is no longer the one that was recorded")]
    Replaced { object: ObjectName },
    #[error("{object} cannot be used: {reason}")]
    Refused { object: ObjectName, reason: String },
    #[error("namespace `{namespace}` still has what would go with it: {}", objects.iter().format(", "))]
    Occupied { namespace: String, objects: NEVec<ObjectName> },
    #[error("claim `{claim}` has {free} bytes free, and {needed} bytes are to stand beside its present files")]
    Room { claim: String, needed: u64, free: u64 },
    #[error("pods still hold claim `{claim}`: {}", pods.iter().format(", "))]
    InUse { claim: String, pods: NEVec<String> },
}

impl KubernetesError {
    pub fn status(&self) -> Option<&Status> { if let Self::Status(status) = self { Some(status) } else { None } }

    pub fn is_transient(&self) -> bool { matches!(self.kind(), ErrorKind::ConnectionAborted | ErrorKind::ResourceBusy | ErrorKind::TimedOut | ErrorKind::Other) }

    pub(crate) fn denied(self) -> Result<Self, Self> { if self.kind() == ErrorKind::PermissionDenied { Ok(self) } else { Err(self) } }

    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Failed { source: CommandError { status: ExitStatus::Exited(129..) | ExitStatus::Signalled(_), .. }, .. }
            | Self::Disconnected { .. }
            | Self::Api(kube::Error::HyperError(_) | kube::Error::Service(_) | kube::Error::ReadEvents(_)) => ErrorKind::ConnectionAborted,
            Self::Kubeconfig(_) | Self::Failed { .. } | Self::Refused { .. } => ErrorKind::InvalidInput,
            Self::Room { .. } => ErrorKind::StorageFull,
            Self::Pending { obstacle, .. } => obstacle.kind(),
            Self::RolloutFailed { obstacle, .. } => match obstacle.kind() {
                ErrorKind::ResourceBusy | ErrorKind::TimedOut => ErrorKind::InvalidInput,
                kind => kind,
            },
            Self::Input(source) => source.kind(),
            Self::Absent { .. } | Self::Replaced { .. } => ErrorKind::NotFound,
            Self::InUse { .. } => ErrorKind::ResourceBusy,
            Self::Unreadable { .. } => ErrorKind::InvalidData,
            Self::Foreign { .. } | Self::Exists { .. } | Self::Occupied { .. } => ErrorKind::AlreadyExists,
            Self::Fenced(_) => ErrorKind::Interrupted,
            Self::TimedOut { .. } => ErrorKind::TimedOut,
            Self::Log { source, .. } => source.kind(),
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

impl From<KubernetesError> for io::Error {
    fn from(failure: KubernetesError) -> Self { Self::new(failure.kind(), failure) }
}

impl From<io::Error> for KubernetesError {
    fn from(source: io::Error) -> Self { source.downcast::<Self>().unwrap_or_else(Self::Input) }
}

impl From<watcher::Error> for KubernetesError {
    fn from(failure: watcher::Error) -> Self {
        match failure {
            watcher::Error::InitialListFailed(source) | watcher::Error::WatchStartFailed(source) | watcher::Error::WatchFailed(source) => source.into(),
            watcher::Error::WatchError(status) => kube::Error::Api(status).into(),
            watcher::Error::NoResourceVersion => Self::Status(Status::failure("nobody can watch this kind of object", "MethodNotAllowed").with_code(405).boxed()),
        }
    }
}
