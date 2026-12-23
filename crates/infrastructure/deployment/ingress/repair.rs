use jiff::Timestamp;
use zirbana_docker::archive::read;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::project::Project;
use zirbana_state::environment::Claim;
use zirbana_state::journal::{OperationAction, OperationId, OperationOutcome, OperationTarget};

use super::{Gateway, finish, observed, publication};
use crate::DeploymentError;

// --- [RECOVERY] -------------------------------------------------------------------------

pub(crate) async fn repair(project: &Project, docker: &Docker, claim: &mut Claim<'_>, operation: &OperationId) -> Result<bool, DeploymentError> {
    let OperationTarget::Ingress(owner) = &operation.target else { return Ok(false) };
    if claim.state().journal().get(operation).is_none_or(|held| held.outcome().is_some()) {
        return Ok(false);
    }
    let publish = OperationId { action: OperationAction::Publish, ..operation.clone() };
    let Some(stored) = claim.state().journal().get(&publish) else { return Ok(false) };
    let gateway = Gateway::new(docker, project, owner);
    let Some(held) = publication(stored)? else {
        if operation != &publish {
            return Ok(false);
        }
        claim.require_current().await?;
        Box::pin(zirbana_docker::replacement::rollback_handover(docker, project, &gateway.name)).await?;
        let reason = "ingress stopped before recording a configuration change".to_owned();
        claim.finish(operation, OperationOutcome::Rejected { reason }, Timestamp::now()).await?;
        return Ok(true);
    };
    let draining = match operation.action {
        OperationAction::Publish => false,
        OperationAction::Drain if stored.outcome() == Some(&OperationOutcome::Applied) => true,
        _ => return Ok(false),
    };
    let project_name = project.to_string();
    let incomplete = claim.state().journal().iter().any(|(id, entry)| match (&id.target, id.action) {
        (OperationTarget::Route(_) | OperationTarget::Tunnel { .. }, OperationAction::Publish | OperationAction::Create) if id.revision == operation.revision =>
            entry.outcome() != Some(&OperationOutcome::Applied),
        (OperationTarget::Tunnel { name, .. }, OperationAction::Create) if name == &project_name => entry.outcome().is_none(),
        _ => false,
    });
    if incomplete || gateway.identity().await?.as_deref() != Some(&held.proxy) || read(docker, &held.proxy, &gateway.file).await?.as_deref() != Some(&held.release.configuration) {
        return Ok(false);
    }
    let routes = held.release.configuration()?;
    let evidence = match operation.action {
        OperationAction::Publish => held.active(docker, &routes).await?.map(serde_json::to_value).transpose()?,
        OperationAction::Drain if routes.loaded(&observed(docker, &held.proxy).await?) => held.drained(docker).await?.map(|()| serde_json::to_value(&held.retired)).transpose()?,
        _ => None,
    };
    let Some(receipt) = evidence else { return Ok(false) };
    if draining || held.retired.is_empty() {
        claim.require_current().await?;
        zirbana_docker::replacement::complete_handover(docker, project, &gateway.name).await?;
    }
    finish(claim, operation, receipt).await.map(|()| true)
}
