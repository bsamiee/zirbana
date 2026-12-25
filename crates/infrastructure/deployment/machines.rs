use core::num::NonZero;
use std::collections::BTreeSet;
use std::io;

use semver::Version;
use zirbana::app::process::{Ready, Restart, Start, Supervision};
use zirbana::container::{Container, Lifetime};
use zirbana::daemon::Scope;
use zirbana::reference::{Id, Kind};
use zirbana_docker::{Daemon, Docker, DockerError};
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::docker::{GROUP, INSTALLER, Installation, RELEASE, prepare};
use zirbana_placement::services::Instance;

use crate::DeploymentError;
use crate::host::paths::{EngineHome, Location};

// --- [MODULES] -------------------------------------------------------------------------

pub mod bootstrap;
pub(crate) mod connections;
pub mod daemons;
pub(crate) mod servers;

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Target {
    pub instances: Vec<Instance>,
    pub containers: Vec<Container<Supervision<Start, Restart, NonZero<u16>>>>,
}

impl Target {
    pub(crate) fn engine_scopes(
        &self,
        machine: &Id<{ Kind::Machine }>,
        daemons: &[zirbana::daemon::Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, Id<{ Kind::Machine }>>],
        supervised: bool,
    ) -> BTreeSet<Scope> {
        let is_expiring = self.containers.iter().any(|unit| matches!(unit.lifetime, Lifetime::Expiring { .. }));
        let probed = daemons.iter().filter(|daemon| daemon.on == *machine && matches!(daemon.keep.ready, Some(Ready::Probe { .. }))).map(|daemon| daemon.scope);
        probed.chain((is_expiring || supervised).then_some(Scope::System)).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn required_release(installation: &Installation, failure: &DockerError) -> Version {
    installation.release.clone().filter(|_| !matches!(failure, DockerError::Outdated { .. })).unwrap_or(RELEASE)
}

pub(crate) async fn engine(connection: zirbana_ssh::Client) -> Result<(zirbana_ssh::Client, Docker, Daemon), DeploymentError> {
    let answered = async |connection: zirbana_ssh::Client| {
        let docker = Docker::connect(zirbana_docker::Host::from(&connection))?;
        let daemon = docker.daemon().await?;
        Ok::<_, DockerError>((connection, docker, daemon))
    };
    match answered(connection.clone()).await {
        Ok(engine) => Ok(engine),
        Err(failure) => {
            let machine = Machine::from(connection);
            let preparing = async {
                let mut prepared = machine.clone();
                let installation = Installation::observe(&prepared, GROUP).await?;
                let release = required_release(&installation, &failure);
                prepare(&mut prepared, &installation.changes(&release), &release, GROUP, async || INSTALLER.read(&reqwest::Client::new()).await).await?;
                let connection = prepared.into_client().ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
                Ok(answered(connection).await?)
            };
            machine.while_locked(&EngineHome::System.path(Location::InstallLock), Privilege::Root, preparing, DeploymentError::from).await
        }
    }
}
