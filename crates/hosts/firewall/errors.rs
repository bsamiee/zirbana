use core::net::IpAddr;
use std::io::ErrorKind;
use std::path::PathBuf;

use zirbana_machine::MachineError;
use zirbana_service_manager::ServiceError;

use crate::listing::Difference;
use crate::manager::Manager;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FirewallError {
    #[error(transparent)]
    Machine(#[from] MachineError),
    #[error(transparent)]
    Service(#[from] ServiceError),
    #[error("`{host}` would refuse the next SSH connection from {caller} to port {port}, where the present one comes from. Add that address to the operators")]
    Excluded { host: String, caller: IpAddr, port: u16 },
    #[error("`{host}` runs {manager}, which refuses what this policy admits. Turn it off with `{}`, or leave the firewall of this host to it", manager.disabling())]
    Managed { host: String, manager: Manager },
    #[error("another program on `{host}` changes the rules of `{ruleset}` while they are loaded. {difference}")]
    Contested { host: String, ruleset: String, difference: Difference },
    #[error("`{host}` has rules of its firewall and has lost {}, which says whose they are. Restore that file, or delete the table when nobody needs it", path.display())]
    Unattributed { host: String, path: PathBuf },
}

impl FirewallError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Machine(source) => source.kind(),
            Self::Service(source) => source.kind(),
            Self::Contested { .. } => ErrorKind::ResourceBusy,
            Self::Excluded { .. } | Self::Managed { .. } => ErrorKind::InvalidInput,
            Self::Unattributed { .. } => ErrorKind::InvalidData,
        }
    }
}
