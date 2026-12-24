use core::time::Duration;

use jiff::Timestamp;
use zirbana_docker::containers::is_running;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{Docker, Project};
use zirbana_reverse_proxy::traefik::proxy::Drain;

use super::gateway::{Gateway, ROUTES, retained_proxy, serving};
use super::publication::{Publication, finish};
use crate::DeploymentError;
use crate::journal::{OperationAction, OperationId, OperationOutcome, OperationTarget};
use crate::state::Claim;

// --- [RECOVERY] ------------------------------------------------------------------------

pub(crate) async fn repair(project: &Project, docker: &Docker, claim: &Claim, operation: &OperationId) -> Result<bool, DeploymentError> {
    let OperationTarget::Ingress(owner) = &operation.target else { return Ok(false) };
    if claim.state().journal().get(operation).is_none_or(|held| held.outcome().is_some()) {
        return Ok(false);
    }
    let publish = OperationId { action: OperationAction::Publish, ..operation.clone() };
    let state = claim.state();
    let Some(stored) = state.journal().get(&publish) else { return Ok(false) };
    let gateway = Gateway::new(docker, project, owner);
    let Some(held) = Publication::recorded(stored)? else {
        if operation != &publish {
            return Ok(false);
        }
        claim.require_current().await?;
        Box::pin(docker.settle(project, &gateway.name, Handover::RollBack)).await?;
        let reason = "ingress stopped before recording a configuration change".to_owned();
        claim.finish(operation, OperationOutcome::Rejected { reason }, Timestamp::now()).await?;
        return Ok(true);
    };
    if operation.action == OperationAction::Drain && stored.outcome() == Some(&OperationOutcome::Applied) {
        let running = docker.container(&held.proxy).await?.is_some_and(|proxy| is_running(&proxy));
        if running && !held.release.configuration.are_loaded(&serving(docker, &held.proxy).loaded().await?) {
            return Ok(false);
        }
        let expired = held.drain_remaining(claim.state().journal().require(operation)?.at()).is_zero();
        let completion = match serving(docker, &held.proxy).drain(&held.change, Duration::ZERO).await? {
            Drain::Deadline if !expired => return Ok(false),
            completion => completion,
        };
        if retained_proxy(docker, project).await?.as_deref() == Some(&held.proxy) {
            claim.require_current().await?;
            docker.settle(project, &gateway.name, Handover::Complete).await?;
        }
        finish(claim, operation, completion).await?;
        return Ok(true);
    }
    if operation.action != OperationAction::Publish {
        return Ok(false);
    }
    let project_name = project.to_string();
    let unfinished_tunnels = claim.state().journal().iter().any(|(id, entry)| match (&id.target, id.action) {
        (OperationTarget::Tunnel { name, .. }, OperationAction::Create) if name == &project_name => entry.outcome().is_none(),
        _ => false,
    });
    if retained_proxy(docker, project).await?.as_deref() != Some(&held.proxy) {
        return Ok(false);
    }
    let installed = serving(docker, &held.proxy).installed(ROUTES).await?.unwrap_or_default();
    let dns = || held.release.dns(&state, operation.revision);
    if installed != held.release.configuration && installed == held.change.previous && dns().flatten().all(|entry| entry.receipts().is_empty()) {
        let reason = "the proxy serves the routes from before this release".to_owned();
        claim.finish(operation, OperationOutcome::Rejected { reason }, Timestamp::now()).await?;
        return Ok(true);
    }
    if installed != held.release.configuration || unfinished_tunnels || dns().any(|entry| entry.and_then(|entry| entry.outcome()) != Some(&OperationOutcome::Applied)) {
        return Ok(false);
    }
    let Some(certificates) = held.active(docker).await? else { return Ok(false) };
    if held.change.retired.is_empty() {
        claim.require_current().await?;
        docker.settle(project, &gateway.name, Handover::Complete).await?;
    }
    held.published(claim, operation, owner, certificates).await.map(|()| true)
}
