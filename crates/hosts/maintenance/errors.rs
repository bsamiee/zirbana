use std::io::ErrorKind;

use zirbana_machine::MachineError;
use zirbana_service_manager::ServiceError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MaintenanceError {
    #[error(transparent)]
    Machine(#[from] MachineError),
    #[error(transparent)]
    Service(#[from] ServiceError),
    #[error("`{host}` runs {distribution}, whose security updates have no known source")]
    Unsupported { host: String, distribution: String },
}

impl MaintenanceError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Machine(source) => source.kind(),
            Self::Service(source) => source.kind(),
            Self::Unsupported { .. } => ErrorKind::Unsupported,
        }
    }
}
