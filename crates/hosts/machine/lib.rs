use core::num::ParseIntError;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum MachineError {
    #[error("`id -u` on `{host}` printed `{printed}`, which holds no user id")]
    Uid { host: String, printed: String, source: ParseIntError },
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::SshError),
    #[error(transparent)]
    Docker(#[from] zirbana_docker::DockerError),
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod baseline;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use baseline::{Held, Installed, Login, Step, converge, install_git, plan, read};
