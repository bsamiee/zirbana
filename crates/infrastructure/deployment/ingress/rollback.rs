use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use validated::Validated;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_docker::{Docker, Project};
use zirbana_state::records::Revision;

use super::gateway::{Gateway, retained_proxy, serving};
use super::publication::{Publication, Release, backend_locations};
use super::{observation_deadline, refused};
use crate::DeploymentError;
use crate::journal::{OperationAction, OperationId, OperationOutcome, OperationTarget};
use crate::state::{Claim, Snapshot};

// --- [HISTORY] -------------------------------------------------------------------------

fn release(state: &Snapshot, revision: Revision) -> Result<Option<(&Id<{ Kind::Machine }>, Publication)>, DeploymentError> {
    state
        .journal()
        .for_revision(revision)
        .find_map(|(id, operation)| match &id.target {
            OperationTarget::Ingress(owner) if id.action == OperationAction::Publish && operation.outcome() == Some(&OperationOutcome::Applied) =>
                Some(Publication::recorded(operation).and_then(|receipt| receipt.map(|held| (owner, held)).ok_or_else(|| refused(owner.name(), "the release has no native ingress receipt")))),
            _ => None,
        })
        .transpose()
}

fn history(state: &Snapshot, current: Revision, prior: Revision) -> Result<Option<(&Id<{ Kind::Machine }>, Publication, Publication)>, DeploymentError> {
    match (release(state, current)?, release(state, prior)?) {
        (Some((owner, current)), Some((previous, prior))) if owner == previous => Ok(Some((owner, current, prior))),
        (None, None) => Ok(None),
        (Some((owner, _)), _) | (_, Some((owner, _))) => Err(refused(owner.name(), "the selected releases have different ingress ownership")),
    }
}

pub(crate) fn rollback_machines(state: &Snapshot, current: Revision, prior: Revision) -> Result<BTreeSet<Name>, DeploymentError> {
    Ok(history(state, current, prior)?
        .into_iter()
        .flat_map(|(owner, _, prior)| core::iter::once(owner.name().clone()).chain(prior.release.backends.into_values().map(|backend| backend.machine)))
        .collect())
}

pub(crate) fn rollback_source(environment: &Name, state: &Snapshot, stable: Revision, active: Revision) -> Result<Revision, DeploymentError> {
    let pending = |revision| {
        state
            .journal()
            .for_revision(revision)
            .find(|(id, operation)| operation.outcome().is_none() && matches!(id.target, OperationTarget::Ingress(_) | OperationTarget::Route(_) | OperationTarget::Tunnel { .. }))
            .map_or(Ok(()), |(id, _)| {
                let machine = match &id.target {
                    OperationTarget::Ingress(owner) => owner.name(),
                    _ => environment,
                };
                Err(refused(machine, format!("{} requires repair before rollback", id.target)))
            })
    };
    pending(active)?;
    if active == stable || release(state, active)?.is_some() { Ok(active) } else { pending(stable).map(|()| stable) }
}

// --- [RESTORE] -------------------------------------------------------------------------

pub(crate) async fn rollback(
    project: &Project,
    engines: &BTreeMap<Name, Docker>,
    (current, prior, transition): (Revision, Revision, Revision),
    claim: &Claim,
    within: Duration,
) -> Result<(), DeploymentError> {
    let state = claim.state();
    let Some((owner, current, prior)) = history(&state, current, prior)? else { return Ok(()) };
    let owner = owner.clone();
    let docker = |name: &Name| engines.get(name).ok_or_else(|| refused(name, "the retained release's ingress engine is unreachable"));
    let gateway = Gateway::new(docker(owner.name())?, project, &owner);
    let proxy = retained_proxy(gateway.docker, project).await?.filter(|id| *id == current.proxy).ok_or_else(|| refused(owner.name(), "the native ingress proxy differs from the release receipt"))?;
    let bound = crate::host::processors()?;
    let resolved = stream::iter(&prior.release.backends)
        .map(async |(archived, held)| {
            let (address, backend) = gateway.endpoint((docker(&held.machine)?, held.origin), &held.machine, &held.container, held.port).await?;
            (backend.container == held.container).then_some((*archived, (address, backend))).ok_or_else(|| refused(&held.machine, "a different native container occupies the retained backend address"))
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Validated<Vec<_>, _>>()
        .ok()
        .map_err(DeploymentError::observations)?;
    let backends = backend_locations(owner.name(), resolved.iter().map(|(_, live)| live))?;
    let addresses = resolved.into_iter().map(|(archived, (live, _))| (archived, live)).collect();
    let configuration = prior.release.configuration.with_upstreams(&addresses)?;
    let release = Release { configuration, backends, names: prior.release.names, domains: BTreeSet::new() };
    let id = OperationId { revision: transition, target: OperationTarget::Ingress(owner.clone()), action: OperationAction::Publish };
    if !release.names.is_empty() && serving(gateway.docker, &proxy).certificates(&release.names.iter().map(ToString::to_string).collect(), Duration::ZERO).await?.is_none() {
        return Err(refused(owner.name(), "the retained routes have no current certificates"));
    }
    gateway.switch(proxy, release, Some(&current.release.configuration), (claim, id), (observation_deadline(within)?, within, bound), async |_, _| Ok(())).await
}
