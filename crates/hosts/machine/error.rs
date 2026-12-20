use core::num::{NonZero, ParseIntError};
use std::path::PathBuf;

use sysexits::ExitCode;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum MachineError {
    #[error("`id -u` on `{host}` printed `{printed}`, which holds no user id")]
    Uid { host: String, printed: String, source: ParseIntError },
    #[error("`{host}` reported a missing or malformed {field}")]
    Reading { host: String, field: &'static str },
    #[error("`{host}` reported an invalid number for {field}")]
    Number { host: String, field: &'static str, source: ParseIntError },
    #[error("`{host}` reported {field} outside the supported range")]
    Range { host: String, field: &'static str },
    #[error("`{host}` reported a malformed Linux boot identity")]
    BootIdentity { host: String, source: uuid::Error },
    #[error("`{host}` reported an invalid Docker release `{printed}`")]
    DockerRelease { host: String, printed: String, source: semver::Error },
    #[error("`{host}` reported malformed filesystem capacity for `{}`", path.display())]
    Filesystem { host: String, path: PathBuf },
    #[error("`{host}` did not report Docker CDI discovery")]
    MissingCdiInventory { host: String },
    #[error("`{host}` has no usable Docker inventory of UUID-addressed GPUs")]
    GpuInventory { host: String },
    #[error("the GPU assignments for container `{container}` are unknown")]
    GpuAssignments { container: String },
    #[error("requested {requested} GPUs, with {available} available for this container")]
    GpuCapacity { requested: NonZero<u16>, available: usize },
    #[error("`{host}` reported malformed network interfaces")]
    InterfaceReport { host: String, source: serde_json::Error },
    #[error("`{host}` reported an invalid address prefix on interface `{interface}`")]
    InterfacePrefix { host: String, interface: String, source: ipnet::PrefixLenError },
    #[error("machine preparation failed while applying {change:?}")]
    Preparation { change: crate::baseline::Change, completed: Vec<crate::baseline::Change>, source: Box<MachineError> },
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::error::SshError),
    #[error(transparent)]
    Docker(#[from] zirbana_docker::error::DockerError),
}

impl From<&MachineError> for ExitCode {
    fn from(value: &MachineError) -> Self {
        match value {
            MachineError::Uid { .. }
            | MachineError::Number { .. }
            | MachineError::Range { .. }
            | MachineError::Reading { .. }
            | MachineError::BootIdentity { .. }
            | MachineError::DockerRelease { .. }
            | MachineError::Filesystem { .. }
            | MachineError::InterfaceReport { .. }
            | MachineError::InterfacePrefix { .. } => Self::Protocol,
            MachineError::MissingCdiInventory { .. } | MachineError::GpuInventory { .. } | MachineError::GpuAssignments { .. } | MachineError::GpuCapacity { .. } => Self::Unavailable,
            MachineError::Preparation { source, .. } => source.as_ref().into(),
            MachineError::Ssh(source) => source.into(),
            MachineError::Docker(source) => source.into(),
        }
    }
}
