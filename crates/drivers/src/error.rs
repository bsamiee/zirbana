use std::io;

use nonempty_collections::NEVec;
use zirbana_planner::PlannerError;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    #[error(transparent)]
    Docker(#[from] zirbana_docker::DockerError),
    #[error(transparent)]
    Image(#[from] zirbana_image::ImageError),
    #[error(transparent)]
    Supervisor(#[from] zirbana_supervisor::SupervisorError),
    #[error(transparent)]
    Shares(#[from] zirbana_shares::SharesError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Plan(Box<PlannerError>),
}

impl From<bollard::errors::Error> for DriverError {
    fn from(value: bollard::errors::Error) -> Self { Self::Docker(value.into()) }
}

impl From<PlannerError> for DriverError {
    fn from(value: PlannerError) -> Self { Self::Plan(Box::new(value)) }
}

impl From<DriverError> for NEVec<DriverError> {
    fn from(value: DriverError) -> Self { Self::new(value) }
}
