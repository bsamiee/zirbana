use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use itertools::{Either, Itertools};
use semver::Version;
use zirbana::app::process::{Lifecycle, Ready, Supervision};
use zirbana::app::source::RegistryConnection;
use zirbana::container::{Container, Lifetime};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};
use zirbana_docker::{Daemon, Docker, DockerError};
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::docker::{GROUP, Installation, RELEASE, Registries, prepare};
use zirbana_placement::services::Instance;
use zirbana_service_manager::supervision::{Restart, Scope, Start};

use crate::DeploymentError;
use crate::host::paths::{EngineHome, Location};

// --- [MODULES] -------------------------------------------------------------------------

pub mod bootstrap;
pub(crate) mod connections;
pub mod daemons;
pub mod removal;
pub(crate) mod servers;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Target {
    pub instances: Vec<Instance>,
    pub containers: Vec<Container<Lifecycle<NonZero<u16>>>>,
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

pub(crate) async fn engine(connection: zirbana_ssh::Client, within: Duration) -> Result<(zirbana_ssh::Client, Docker, Daemon), DeploymentError> {
    let answered = async |client: zirbana_ssh::Client| {
        let docker = Docker::connect(zirbana_docker::Host::from(&client))?;
        let daemon = docker.daemon().await?;
        Ok::<_, DockerError>((client, docker, daemon))
    };
    match answered(connection.clone()).await {
        Ok(engine) => Ok(engine),
        Err(failure) => {
            let machine = Machine::from(connection);
            let preparing = async {
                let mut prepared = machine.clone();
                let installation = Installation::observe(&prepared, GROUP).await?;
                let (release, receipt) = (required_release(&installation, &failure), EngineHome::System.path(Location::DockerReceipt));
                prepare(&mut prepared, &installation.changes(&release), &release, GROUP, &receipt, within).await?;
                Ok(answered(prepared.into_client()?).await?)
            };
            machine.while_locked(&EngineHome::System.path(Location::InstallLock), Privilege::Root, preparing, DeploymentError::from).await
        }
    }
}

pub(crate) fn registries(document: &Document) -> Registries {
    let (http, authorities) = document.registries.iter().partition_map(|(host, connection)| match connection {
        RegistryConnection::Http => Either::Left(host.to_string()),
        RegistryConnection::Authority(certificate) => Either::Right((host.to_string(), certificate.to_string())),
    });
    Registries { http, authorities }
}

pub(crate) async fn allow_registries(connection: &zirbana_ssh::Client, declared: &Registries) -> Result<(), DeploymentError> {
    let machine = Machine::from(connection.clone());
    if declared.missing(&machine).await? == Registries::default() {
        return Ok(());
    }
    let allowing = async { Ok(declared.allow(&machine).await?) };
    machine.while_locked(&EngineHome::System.path(Location::InstallLock), Privilege::Root, allowing, DeploymentError::from).await
}
