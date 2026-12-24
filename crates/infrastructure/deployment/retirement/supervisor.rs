use zirbana::names::Name;
use zirbana_docker::{Docker, Host, Project};
use zirbana_machine::Machine;

use super::RemovalError;
use crate::DeploymentError;
use crate::host::processors;
use crate::machines::daemons::{manager, service_prefix};

pub(super) async fn retire(docker: &Docker, name: &Name, project: &Project) -> Result<(), DeploymentError> {
    let Host::Ssh(connection) = docker.host() else {
        return Err(RemovalError::refused(format!("the supervisor on {name} has no SSH connection")).into());
    };
    let (host, prefix, bound) = (Machine::from(connection.clone()), service_prefix(project), processors()?);
    let home = host.home().await?;
    let manager = manager(host, &home);
    manager.recover(&prefix, bound).await?;
    let observation = manager.observe(&prefix, &[], bound).await?;
    let plan = manager.plan(&prefix, &[], &observation)?;
    Ok(manager.apply(&plan, bound).await?)
}
