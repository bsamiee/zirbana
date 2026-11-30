// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum MachineError {
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::SshError),
    #[error(transparent)]
    Docker(#[from] zirbana_docker::DockerError),
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod baseline;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use baseline::{Held, Installed, Login, Read, Step, baseline, converged, held, read};
