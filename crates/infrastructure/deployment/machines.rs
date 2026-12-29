use core::time::Duration;

use itertools::{Either, Itertools};
use zirbana::app::source::RegistryConnection;
use zirbana::project::Document;
use zirbana_docker::{Docker, DockerError};
use zirbana_machine::Machine;
use zirbana_machine::docker::{GROUP, Installation, RELEASE, Registries, prepare};
use zirbana_ssh::Client;

use self::bootstrap::while_locked;
use crate::DeploymentError;
use crate::host::paths::{EngineHome, Location};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod aliases;
pub mod bootstrap;
pub(crate) mod configuration;
pub(crate) mod connections;
pub mod daemons;
pub mod removal;
pub(crate) mod servers;
pub(crate) mod storage;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn prepare_docker(connection: Client, within: Duration) -> Result<Client, DeploymentError> {
    let answers = async |client: &Client| Docker::connect(zirbana_docker::Host::from(client))?.daemon().await;
    let Err(failure) = answers(&connection).await else { return Ok(connection) };
    let machine = Machine::from(connection);
    let preparing = async {
        let prepare_after = async |failure: DockerError, mut host: Machine| {
            let installation = Installation::observe(&host, GROUP).await?;
            let current = installation.release.clone().filter(|_| !matches!(failure, DockerError::Outdated { .. }));
            let (release, receipt) = (current.unwrap_or(RELEASE), EngineHome::System.path(Location::DockerReceipt));
            prepare(&mut host, &installation.changes(&release), &release, GROUP, &receipt, within).await?;
            Ok::<_, DeploymentError>(host.into_client()?)
        };
        let started = prepare_after(failure, machine.clone()).await?;
        let prepared = match answers(&started).await {
            Err(outdated @ DockerError::Outdated { .. }) => prepare_after(outdated, started.into()).await?,
            Ok(_) | Err(_) => started,
        };
        answers(&prepared).await?;
        Ok(prepared)
    };
    while_locked(&machine, EngineHome::System, preparing).await
}

pub(crate) fn registries(document: &Document) -> Registries {
    let (http, authorities) = document.registries.iter().partition_map(|(host, connection)| match connection {
        RegistryConnection::Http => Either::Left(host.to_string()),
        RegistryConnection::Authority(certificate) => Either::Right((host.to_string(), certificate.to_string())),
    });
    Registries { http, authorities }
}

pub(crate) async fn allow_registries(connection: &Client, declared: &Registries) -> Result<(), DeploymentError> {
    let machine = Machine::from(connection.clone());
    if declared.missing(&machine).await? == Registries::default() {
        return Ok(());
    }
    while_locked(&machine, EngineHome::System, async { Ok(declared.allow(&machine).await?) }).await
}
