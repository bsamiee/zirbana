use core::error::Error;
use core::fmt;
use core::net::IpAddr;
use std::io::ErrorKind;
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana_firewall::Manager;
use zirbana_kubernetes::KubernetesError;
use zirbana_kubernetes::nodes::Occupant;
use zirbana_machine::MachineError;
use zirbana_service_manager::ServiceError;

use crate::configuration::{InvalidToken, NodeName, ReservedOption, Role};
use crate::snapshots::Unrestorable;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Unsuitable {
    #[error("none of its interfaces has the address {0}")]
    Address(IpAddr),
    #[error("its kernel has no module {}", .0.iter().format(", "))]
    Modules(Vec<String>),
    #[error("it enforces SELinux, and K3s has no policy for {0}")]
    Policy(String),
    #[error("{0} decides about its firewall and drops the traffic of pods. Turn it off with `{command}`", command = .0.disabling())]
    Firewall(Manager),
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum K3sError {
    #[error(transparent)]
    Machine(#[from] MachineError),
    #[error(transparent)]
    Service(#[from] ServiceError),
    #[error(transparent)]
    Kubernetes(#[from] KubernetesError),
    #[error(transparent)]
    Reserved(#[from] ReservedOption),
    #[error(transparent)]
    Token(#[from] InvalidToken),
    #[error(transparent)]
    Unrestorable(#[from] Unrestorable),
    #[error("`{host}` cannot run K3s: {reason}")]
    Unsuitable { host: String, reason: Unsuitable },
    #[error("`{host}` has a K3s that somebody else installed, as `{}` shows", path.display())]
    Foreign { host: String, path: PathBuf },
    #[error("`{host}` is a K3s {role}, which leaves before it takes another role")]
    OtherRole { host: String, role: Role },
    #[error("the K3s {role} on `{host}` failed{}", because(reason.as_deref()))]
    Failed { host: String, role: Role, reason: Option<String> },
    #[error("the K3s {role} on `{host}` is not ready yet{}", because(reason.as_deref()))]
    NotReady { host: String, role: Role, reason: Option<String> },
    #[error("containers of K3s are left on `{host}`: {}", .left.iter().format(", "))]
    StillRunning { host: String, left: NEVec<String> },
    #[error("`{host}` has no login to a cluster, as K3s never got ready there")]
    Unstarted { host: String },
    #[error("no server of the cluster answers")]
    NoServer,
    #[error("no way to `{node}` is known")]
    Unreached { node: NodeName },
    #[error("pods stay on `{node}`: {}", .occupants.iter().format(", "))]
    Occupied { node: NodeName, occupants: NEVec<Occupant> },
    #[error("K3s took no snapshot on `{node}`{}", because(reason.as_deref()))]
    NoSnapshot { node: NodeName, reason: Option<String> },
    #[error("no address of snapshot `{name}` in its bucket could be signed")]
    Unsigned { name: String, source: Box<dyn Error + Send + Sync> },
    #[error("snapshot `{name}` on `{host}` is damaged or belongs to another token")]
    Damaged { host: String, name: String },
    #[error("snapshot `{name}` is in no bucket and on no disk of a declared server that answers")]
    OutOfReach { name: String },
    #[error(transparent)]
    Request(#[from] http::Error),
}

impl K3sError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Machine(failure) | Self::Service(ServiceError::Machine(failure)) if failure.is_connection_lost() => ErrorKind::ConnectionAborted,
            Self::Machine(failure) | Self::Service(ServiceError::Machine(failure)) => failure.kind(),
            Self::Kubernetes(failure) => failure.kind(),
            Self::Unsuitable { .. } => ErrorKind::Unsupported,
            Self::Reserved(_) | Self::Token(_) | Self::Unrestorable(_) | Self::Unsigned { .. } | Self::Request(_) => ErrorKind::InvalidInput,
            Self::Foreign { .. } | Self::OtherRole { .. } => ErrorKind::AlreadyExists,
            Self::NotReady { .. } => ErrorKind::TimedOut,
            Self::StillRunning { .. } | Self::Occupied { .. } => ErrorKind::ResourceBusy,
            Self::Damaged { .. } => ErrorKind::InvalidData,
            Self::Unstarted { .. } | Self::NoSnapshot { .. } | Self::OutOfReach { .. } => ErrorKind::NotFound,
            Self::NoServer | Self::Unreached { .. } => ErrorKind::HostUnreachable,
            Self::Service(_) | Self::Failed { .. } => ErrorKind::Other,
        }
    }

    pub(crate) fn is_silence(&self) -> bool {
        let is_unheard = matches!(self.kind(), ErrorKind::ConnectionAborted | ErrorKind::ConnectionRefused | ErrorKind::HostUnreachable | ErrorKind::TimedOut);
        is_unheard && matches!(self, Self::Machine(_) | Self::Service(_) | Self::Kubernetes(_))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn because(reason: Option<&str>) -> impl fmt::Display { reason.into_iter().format_with("", |reason, write| write(&format_args!(": {reason}"))) }
