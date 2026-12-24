use jiff::Timestamp;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{Docker, Project};

use super::gateway::{Gateway, retained_proxy, serving};
use super::publication::{Publication, file};
use crate::DeploymentError;
use crate::journal::{OperationId, OperationOutcome, OperationTarget};
use crate::state::Claim;

// --- [RECOVERY] ------------------------------------------------------------------------

pub(crate) async fn repair(project: &Project, docker: &Docker, claim: &Claim, operation: &OperationId) -> Result<bool, DeploymentError> {
    let OperationTarget::Ingress { machine, owner } = &operation.target else { return Ok(false) };
    let state = claim.state();
    let Some(stored) = state.journal().get(operation).filter(|held| held.outcome().is_none()) else { return Ok(false) };
    let (gateway, reject) = (Gateway::new(docker, project, machine), async |reason: &str| {
        claim.finish(operation, OperationOutcome::Rejected { reason: reason.to_owned() }, Timestamp::now()).await?;
        Ok(true)
    });
    let Some(held) = Publication::recorded(stored)? else {
        claim.require_current().await?;
        Box::pin(docker.settle(project, &gateway.name, Handover::RollBack)).await?;
        return reject("ingress stopped before recording a configuration change").await;
    };
    if retained_proxy(docker, project).await?.as_deref() != Some(&held.proxy) {
        return Ok(false);
    }
    let proxy = serving(docker, &held.proxy);
    let installed = proxy.installed(&file(owner)).await?.unwrap_or_default();
    let is_served = installed == held.release.configuration && held.release.configuration.are_loaded(&proxy.loaded().await?);
    let is_announced = held.release.dns(&state, operation.revision).all(|entry| entry.and_then(|entry| entry.outcome()) == Some(&OperationOutcome::Applied));
    match installed == held.change.previous {
        true if !is_served => reject("the proxy serves the routes from before this release").await,
        _ if is_served && is_announced => gateway.commit(owner, (claim, operation.revision)).await.map(|()| true),
        _ => Ok(false),
    }
}
