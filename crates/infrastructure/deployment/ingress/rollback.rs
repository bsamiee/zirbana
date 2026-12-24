use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::Itertools;
use validated::Validated;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::{Docker, Project};
use zirbana_state::records::Revision;

use super::gateway::{Gateway, retained_proxy, serving};
use super::publication::{Expected, Publication, Release, backend_locations};
use super::{LEAVES_WITHIN, refused};
use crate::DeploymentError;
use crate::journal::{OperationAction, OperationOutcome, OperationTarget};
use crate::state::{Claim, Snapshot};

// --- [HISTORY] -------------------------------------------------------------------------

struct History<'state> {
    gateway: &'state Id<{ Kind::Machine }>,
    current: BTreeMap<&'state Address, Publication>,
    prior: BTreeMap<&'state Address, Publication>,
}

fn release(state: &Snapshot, revision: Revision) -> Result<Vec<(&Id<{ Kind::Machine }>, &Address, Publication)>, DeploymentError> {
    let published = state.journal().for_revision(revision).filter_map(|(id, operation)| match &id.target {
        OperationTarget::Ingress { machine, owner } if id.action == OperationAction::Publish && operation.outcome() == Some(&OperationOutcome::Applied) => Some((machine, owner, operation)),
        _ => None,
    });
    let recorded = published.map(|(machine, owner, operation)| {
        let held = Publication::recorded(operation)?.ok_or_else(|| refused(machine.name(), format!("the release has no native ingress receipt for {owner}")))?;
        Ok((machine, owner, held))
    });
    recorded.collect()
}

fn history(state: &Snapshot, current: Revision, prior: Revision) -> Result<Option<History<'_>>, DeploymentError> {
    let (current, prior) = (release(state, current)?, release(state, prior)?);
    let machines = current.iter().chain(&prior).map(|(machine, ..)| *machine).collect::<BTreeSet<_>>();
    let by_owner = |held: Vec<(_, _, _)>| held.into_iter().map(|(_, owner, held)| (owner, held)).collect();
    match (machines.first(), machines.len()) {
        (None, _) => Ok(None),
        (Some(gateway), 1) => Ok(Some(History { gateway, current: by_owner(current), prior: by_owner(prior) })),
        (Some(gateway), _) => Err(refused(gateway.name(), "the selected releases have different ingress ownership")),
    }
}

pub(crate) fn rollback_machines(state: &Snapshot, current: Revision, prior: Revision) -> Result<BTreeSet<Name>, DeploymentError> {
    Ok(history(state, current, prior)?
        .into_iter()
        .flat_map(|History { gateway, prior, .. }| {
            let backends = prior.into_values().flat_map(|held| held.release.backends.into_values().map(|backend| backend.machine));
            core::iter::once(gateway.name().clone()).chain(backends).collect::<Vec<_>>()
        })
        .collect())
}

pub(crate) fn rollback_source(environment: &Name, state: &Snapshot, stable: Revision, active: Revision) -> Result<Revision, DeploymentError> {
    let pending = |revision| {
        let unfinished = state
            .journal()
            .for_revision(revision)
            .find(|(id, operation)| operation.outcome().is_none() && matches!(id.target, OperationTarget::Ingress { .. } | OperationTarget::Route(_) | OperationTarget::Tunnel { .. }));
        unfinished.map_or(Ok(()), |(id, _)| {
            let machine = if let OperationTarget::Ingress { machine, .. } = &id.target { machine.name() } else { environment };
            Err(refused(machine, format!("{} requires repair before rollback", id.target)))
        })
    };
    pending(active)?;
    if active == stable || !release(state, active)?.is_empty() { Ok(active) } else { pending(stable).map(|()| stable) }
}

// --- [RESTORE] -------------------------------------------------------------------------

pub(crate) async fn rollback(project: &Project, engines: &BTreeMap<Name, Docker>, (current, prior, transition): (Revision, Revision, Revision), claim: &Claim) -> Result<(), DeploymentError> {
    let (state, bound) = (claim.state(), crate::host::processors());
    let Some(History { gateway: machine, mut current, mut prior }) = history(&state, current, prior)? else { return Ok(()) };
    let docker = |name: &Name| engines.get(name).ok_or_else(|| refused(name, "the retained release's ingress engine is unreachable"));
    let gateway = Gateway::new(docker(machine.name())?, project, machine);
    let is_current = |proxy: &String| current.values().all(|held| held.proxy == *proxy);
    let proxy = retained_proxy(gateway.docker, project).await?.filter(is_current).ok_or_else(|| refused(machine.name(), "the native ingress proxy differs from the release receipt"))?;
    for owner in current.keys().chain(prior.keys()).copied().sorted().dedup() {
        let before = current.remove(owner);
        let release = match prior.remove(owner) {
            None => Release::default(),
            Some(Publication { release, .. }) => {
                let resolved = stream::iter(&release.backends)
                    .map(async |(archived, held)| {
                        let (address, backend) = gateway.endpoint((docker(&held.machine)?, held.origin), &held.machine, &held.container, held.port).await?;
                        (backend.container == held.container)
                            .then_some((*archived, (address, backend)))
                            .ok_or_else(|| refused(&held.machine, "a different native container occupies the retained backend address"))
                    })
                    .buffered(bound.get())
                    .collect::<Vec<_>>()
                    .await
                    .into_iter()
                    .collect::<Validated<Vec<_>, _>>()
                    .ok()?;
                let backends = backend_locations(machine.name(), resolved.iter().map(|(_, live)| live))?;
                let addresses = resolved.into_iter().map(|(archived, (live, _))| (archived, live)).collect();
                Release { configuration: release.configuration.with_upstreams(&addresses)?, backends, names: release.names, domains: BTreeSet::new() }
            }
        };
        if !release.names.is_empty() && serving(gateway.docker, &proxy).certificates(&release.names.iter().map(ToString::to_string).collect(), core::time::Duration::ZERO).await?.is_none() {
            return Err(refused(machine.name(), "the retained routes have no current certificates"));
        }
        let expected = Expected::Released(before.as_ref().map(|held| &held.release.configuration));
        gateway.switch(&proxy, (owner, release), expected, (claim, transition), (LEAVES_WITHIN, bound)).await?;
        gateway.commit(owner, (claim, transition)).await?;
    }
    Ok(())
}
