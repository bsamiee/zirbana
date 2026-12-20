use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use zirbana_docker::endpoint::Docker;
use zirbana_docker::project::Project;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::names::Name;
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{EnvironmentLock, EnvironmentState};
use zirbana_state::journal::{OperationAction, OperationId, OperationOutcome, OperationTarget};

use super::{Gateway, Publication, Release, publication, refused, route_error};
use crate::error::DeploymentError;

// --- [HISTORY] -------------------------------------------------------------------------

fn release(state: &EnvironmentState, revision: Revision) -> Result<Option<(&Id<{ Kind::Machine }>, Publication)>, DeploymentError> {
    state
        .journal()
        .iter()
        .find_map(|(id, operation)| match &id.target {
            OperationTarget::Ingress(owner) if id.revision == revision && id.action == OperationAction::Publish && operation.outcome() == Some(&OperationOutcome::Applied) =>
                Some(publication(operation).and_then(|receipt| receipt.map(|held| (owner, held)).ok_or_else(|| refused(owner.name(), "the release has no native ingress receipt")))),
            _ => None,
        })
        .transpose()
}

fn history(state: &EnvironmentState, current: Revision, prior: Revision) -> Result<Option<(&Id<{ Kind::Machine }>, Publication, Publication)>, DeploymentError> {
    match (release(state, current)?, release(state, prior)?) {
        (Some((owner, current)), Some((previous, prior))) if owner == previous && current.proxy == prior.proxy => Ok(Some((owner, current, prior))),
        (None, None) => Ok(None),
        (Some((owner, _)), _) | (_, Some((owner, _))) => Err(refused(owner.name(), "the selected releases have different ingress ownership")),
    }
}

pub(crate) fn rollback_machines(state: &EnvironmentState, current: Revision, prior: Revision) -> Result<BTreeSet<Name>, DeploymentError> {
    Ok(history(state, current, prior)?
        .into_iter()
        .flat_map(|(owner, _, prior)| core::iter::once(owner.name().clone()).chain(prior.release.backends.into_values().map(|backend| backend.machine)))
        .collect())
}

// --- [RESTORE] --------------------------------------------------------------------------

pub(crate) async fn rollback(
    project: &Project,
    engines: &BTreeMap<Name, Docker>,
    (current, prior, transition): (Revision, Revision, Revision),
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
    within: Duration,
) -> Result<(), DeploymentError> {
    let Some((owner, current, prior)) = history(state, current, prior)? else { return Ok(()) };
    let owner = owner.clone();
    let docker = |name: &Name| engines.get(name).ok_or_else(|| refused(name, "the retained release's ingress engine is unreachable"));
    let gateway = Gateway::new(docker(owner.name())?, project, &owner);
    let proxy = gateway.identity().await?.filter(|id| *id == current.proxy).ok_or_else(|| refused(owner.name(), "the native ingress proxy differs from the release receipt"))?;
    let backends = futures::future::try_join_all(prior.release.backends.iter().map(async |(archived, held)| {
        let (address, backend) = gateway.endpoint((docker(&held.machine)?, held.origin), &held.machine, &held.container, held.port).await?;
        (backend.container == held.container).then_some((*archived, (address, backend))).ok_or_else(|| refused(&held.machine, "a different native container occupies the retained backend address"))
    }))
    .await?;
    let addresses = backends.iter().map(|(prior, (live, _))| (*prior, *live)).collect();
    let routes = prior.release.configuration()?.rebound(&addresses).map_err(route_error)?;
    let release = Release { configuration: routes.configuration().map_err(route_error)?, backends: backends.into_iter().map(|(_, backend)| backend).collect(), names: prior.release.names };
    let id = OperationId { revision: transition, target: OperationTarget::Ingress(owner.clone()), action: OperationAction::Publish };
    gateway.switch(proxy, release, Some(&current.release.configuration()?), (state, lock, id), (within, crate::host::processors()?)).await
}
