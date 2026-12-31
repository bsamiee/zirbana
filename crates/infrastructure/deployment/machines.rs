use core::time::Duration;

use zirbana_docker::{Docker, Host};
use zirbana_machine::Machine;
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
pub(crate) mod failure_domains;
pub(crate) mod fencing;
pub(crate) mod filesystems;
pub mod hosts;
pub(crate) mod memberships;
pub mod removal;
pub(crate) mod servers;
pub(crate) mod storage;
pub mod supervisor;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn prepare_docker(client: Client, within: Duration) -> Result<Client, DeploymentError> {
    let machine = Machine::from(client.clone());
    let answers = async || Docker::connect(machine.clone().into())?.daemon().await;
    if answers().await.is_ok() {
        return Ok(client);
    }
    let receipt = EngineHome::System.path(Location::DockerReceipt);
    let prepared = while_locked(&machine, EngineHome::System, async { Ok(Host::prepare(machine.clone(), &receipt, within).await?) }).await?;
    Ok(prepared.client().cloned().unwrap_or(client))
}
