use core::num::NonZero;
use std::collections::BTreeSet;

use zirbana::app::process::{Ready, Restart, Start, Supervision};
use zirbana::container::{Container, Lifetime};
use zirbana::daemon::Scope;
use zirbana::reference::{Id, Kind};
use zirbana_docker::{Daemon, Docker};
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

#[derive(Default)]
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
        let expiring = self.containers.iter().filter(|unit| matches!(unit.lifetime, Lifetime::Expiring { .. })).map(|_| Scope::System);
        let probed = daemons.iter().filter(|daemon| daemon.on == *machine && matches!(daemon.keep.ready, Some(Ready::Probe { .. }))).map(|daemon| daemon.scope);
        expiring.chain(probed).chain(supervised.then_some(Scope::System)).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn engine(connection: zirbana_ssh::Client) -> Result<(zirbana_ssh::Client, Docker, Daemon), DeploymentError> {
    let docker = Docker::connect(zirbana_docker::Host::from(&connection))?;
    match docker.daemon().await {
        Ok(daemon) => Ok((connection, docker, daemon)),
        Err(error) => {
            let machine = Machine::from(connection.clone());
            machine
                .while_locked(
                    &EngineHome::System.path(Location::InstallLock),
                    Privilege::Root,
                    async {
                        let mut machine = machine.clone();
                        let changes = Installation::observe(&machine, GROUP).await?.changes(&RELEASE);
                        if changes.is_empty() {
                            let daemon = docker.daemon().await.map_err(|_| error)?;
                            Ok((connection, docker, daemon))
                        } else {
                            prepare(&mut machine, &changes, &RELEASE, GROUP, async || INSTALLER.read(&reqwest::Client::new()).await).await?;
                            let client = machine.into_client().ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotConnected))?;
                            let prepared = Docker::connect(zirbana_docker::Host::from(&client))?;
                            let daemon = prepared.daemon().await?;
                            Ok((client, prepared, daemon))
                        }
                    },
                    DeploymentError::from,
                )
                .await
        }
    }
}
