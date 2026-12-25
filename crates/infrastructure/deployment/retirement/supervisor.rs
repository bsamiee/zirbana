use std::path::Path;

use zirbana::names::Name;
use zirbana_docker::{Docker, Host, Project};
use zirbana_machine::Machine;

use super::RemovalError;
use crate::DeploymentError;
use crate::host::processors;
use crate::machines::daemons::{manager, supervise};
use crate::state::Snapshot;

pub(super) async fn retire(docker: &Docker, name: &Name, project: &Project, state: &Snapshot) -> Result<(), DeploymentError> {
    let Host::Ssh(connection) = docker.host() else {
        return Err(RemovalError::refused(format!("the supervisor on {name} has no SSH connection")).into());
    };
    let host = Machine::from(connection.clone());
    let home = host.home().await?;
    supervise(&manager(host, &home), Path::new("/"), project, None, &[], &|daemon| state.protection(&daemon.into()).is_none(), processors()).await
}
