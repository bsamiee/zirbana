use zirbana_docker::archive::read;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::project::Project;
use zirbana_state::environment::{EnvironmentLock, EnvironmentState};
use zirbana_state::journal::{OperationAction, OperationId, OperationOutcome, OperationTarget};

use super::{Gateway, finish, observed, publication};
use crate::error::DeploymentError;

// --- [RECOVERY] -------------------------------------------------------------------------

pub(crate) async fn repair(project: &Project, docker: &Docker, state: &mut EnvironmentState, claim: &mut EnvironmentLock<'_>, operation: &OperationId) -> Result<bool, DeploymentError> {
    let OperationTarget::Ingress(owner) = &operation.target else { return Ok(false) };
    if state.journal().get(operation).is_none_or(|held| held.outcome().is_some()) {
        return Ok(false);
    }
    let publish = OperationId { action: OperationAction::Publish, ..operation.clone() };
    let Some(stored) = state.journal().get(&publish) else { return Ok(false) };
    let Some(held) = publication(stored)? else { return Ok(false) };
    let gateway = Gateway::new(docker, project, owner);
    if gateway.identity().await?.as_deref() != Some(&held.proxy) || read(docker, &held.proxy, &gateway.file).await?.as_deref() != Some(&held.release.configuration) {
        return Ok(false);
    }
    let routes = held.release.configuration()?;
    let evidence = match operation.action {
        OperationAction::Publish => held.active(docker, &routes).await?.map(serde_json::to_value).transpose()?,
        OperationAction::Drain if stored.outcome() == Some(&OperationOutcome::Applied) && routes.loaded(&observed(docker, &held.proxy).await?) =>
            held.drained(docker).await?.map(|()| serde_json::to_value(&held.retired)).transpose()?,
        _ => None,
    };
    match evidence {
        Some(evidence) => finish(state, claim, operation, evidence).await.map(|()| true),
        None => Ok(false),
    }
}
