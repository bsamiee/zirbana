use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ContainerInspectResponse;
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana_docker::containers::labels;
use zirbana_docker::projects::replacement::must_stop_before;
use zirbana_docker::{Conflict, ConflictOwner, Docker, DockerError, Label, Project};
use zirbana_provisioning::record::Record;
use zirbana_state::records::Revision;

use super::history::{evidence, guard, history, slot, workloads};
use super::{Change, RestoreError, Rollback, Slot};
use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::application::container::process_name;
use crate::application::task::{Attempt, Purpose};
use crate::host::{Host, Run};
use crate::journal::{OperationAction, OperationOutcome, OperationTarget};
use crate::operator::Operator;
use crate::ownership::{WorkloadLabel, labelled};
use crate::release::lineage;
use crate::state::{ClaimStore, DeploymentIdentity};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Preparation {
    pub(super) storage: ClaimStore,
    pub(super) identity: DeploymentIdentity,
    pub(super) project: Project,
    pub(super) engines: BTreeMap<Name, Docker>,
    pub(super) bound: NonZero<usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn prepare(
    run: &Run,
    document: &Document,
    environment: &Name,
    host: &Host,
    requested: Option<Uuid>,
    proposed: Option<Revision>,
) -> Result<(Rollback, Option<Preparation>), DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let operator = Operator::open(run, document, Some(named), host, Scope::Access).await?;
    let storage = operator.store().await?;
    let store = &storage;
    let state = store.inspect(environment).await?.0.ok_or(RestoreError::Unapplied)?;
    let revisions = state.history().map(|release| release.revision).collect::<Vec<_>>();
    let current = state.applied().ok_or(RestoreError::Unapplied)?.revision;
    let basis = state.basis()?;
    let backend = document.backend.clone();
    let current_lineage = lineage(&state, current).collect::<BTreeSet<_>>();
    if let Some((from, to)) = history(&state, current).filter(|(_, to)| state.pending().is_none() && requested.is_none_or(|wanted| wanted == to.id || wanted == current.id)) {
        return Ok((
            Rollback { backend, environment: environment.clone(), current: from, active: from, ingress: from, target: to, revision: current, basis, changes: Vec::new(), completed: true },
            None,
        ));
    }
    let fresh = || proposed.unwrap_or_else(|| Revision::new(host.started));
    let choose = || {
        revisions
            .iter()
            .copied()
            .skip_while(|candidate| *candidate != current)
            .skip(1)
            .find(|candidate| requested.map_or_else(|| !current_lineage.contains(candidate), |wanted| wanted == candidate.id))
            .ok_or_else(|| requested.map_or(RestoreError::NoHistory, RestoreError::UnknownRevision))
    };
    let (active, target, revision) = match state.pending() {
        Some(pending) => match history(&state, pending.revision) {
            Some((from, to)) => requested.is_none_or(|wanted| wanted == to.id).then_some((from, to, pending.revision)).ok_or(RestoreError::InProgress(to))?,
            None => {
                let stable = evidence(&state, current)?;
                let pending_guard = guard(&state, pending.revision, false).ok_or(RestoreError::Pending(pending.revision))?;
                (stable == pending_guard).ok_or(RestoreError::Infrastructure(pending.revision))?;
                let target = match requested {
                    Some(wanted) if wanted != current.id => choose()?,
                    _ => current,
                };
                (pending.revision, target, fresh())
            }
        },
        None => (current, choose()?, fresh()),
    };
    let identity = state.history().find(|identity| identity.revision == target).map(|identity| DeploymentIdentity { revision, ..identity.clone() }).ok_or(RestoreError::UnknownRevision(target.id))?;
    let crossed = revisions.iter().copied().skip_while(|intervening| *intervening != current).take_while(|intervening| *intervening != target).collect::<Vec<_>>();
    let guard = evidence(&state, current)?;
    for &intervening in crossed.iter().filter(|&&intervening| intervening != current) {
        (guard == evidence(&state, intervening)?).then_some(()).ok_or(RestoreError::Infrastructure(intervening))?;
    }
    (guard == evidence(&state, target)?).then_some(()).ok_or(RestoreError::Infrastructure(target))?;
    let ran_since = |record: &Record<Address>| {
        let attempt = Attempt::latest(record)?;
        let request = record.latest.as_ref().or(record.standing.as_ref())?;
        Some(attempt.container.is_some() && attempt.purpose != Purpose::Release(identity.fingerprint) && request.at > target.at)
    };
    if let Some((address, _)) = state.records.iter().find(|(address, record)| matches!(address.segments(), [Segment::App(_), Segment::Process(_)]) && ran_since(record) == Some(true)) {
        return Err(RestoreError::UnresolvedEffects(Box::new(address.clone())).into());
    }
    if let Some((id, _)) = state.journal().iter().find(|(id, entry)| match (&id.target, id.action, entry.outcome()) {
        (OperationTarget::Ingress { .. }, _, None) => id.revision != revision,
        (OperationTarget::Ingress { .. }, OperationAction::Publish, Some(OperationOutcome::Rejected { .. })) => id.revision == revision,
        _ => false,
    }) {
        let machine = match &id.target {
            OperationTarget::Ingress { machine, .. } => machine.name(),
            _ => environment,
        };
        let reason = if id.revision == revision { format!("{} was rejected and cannot complete rollback", id.target) } else { format!("{} requires repair before rollback", id.target) };
        return Err(DeploymentError::Unsupported { target: machine.clone(), reason });
    }
    if let Some(address) = state.records.iter().find(|(address, record)| matches!(address.segments(), [Segment::Route(_)]) && record.open().is_some()).map(|(address, _)| address) {
        return Err(crate::storage::refused(address, "has an unfinished change that requires repair before rollback"));
    }
    let ingress = crate::ingress::rollback_source(environment, &state, current, active)?;
    let ingress_hosts = crate::ingress::rollback_machines(&state, ingress, target)?;
    let mut running = workloads(&state, current);
    if active != current {
        running.extend(workloads(&state, active));
    }
    let retained = workloads(&state, target);
    let unsettled = (active != current)
        .then(|| state.journal().for_revision(active))
        .into_iter()
        .flatten()
        .filter_map(|(id, operation)| (operation.outcome() != Some(&OperationOutcome::Applied)).then(|| slot(id)).flatten());
    let slots = running.keys().chain(retained.keys()).cloned().chain(unsettled).collect::<BTreeSet<_>>();
    let required = slots.iter().map(|slot| slot.machine.name()).chain(&ingress_hosts).collect::<BTreeSet<_>>();
    let bound = run.parallel;
    let machines = named.machines.iter().filter(|machine| machine.uses_ssh()).map(|machine| (machine.id.name(), machine)).collect::<BTreeMap<_, _>>();
    let connections = operator.connections(named);
    let engines = gathered(required.into_iter().map(|name| (name, ())), bound, async |name, ()| {
        let machine = machines.get(name).ok_or_else(|| RestoreError::MissingMachine(name.clone()))?;
        Ok((name.clone(), connections.docker(machine, &state).await?))
    })
    .await?
    .into_iter()
    .collect();
    let changes = gathered(slots.iter().map(|slot| (slot.machine.name(), slot)), bound, async |machine, slot| {
        let mut change = Change { slot: slot.clone(), current: running.get(slot).cloned(), retained: retained.get(slot).cloned(), stop_first: false };
        let (_, live, previous) = observe(&change, engine(&engines, machine)?, &operator.project).await?;
        change.stop_first = stops_before(live.as_ref(), previous.as_ref());
        change.current = live.and_then(|container| container.id);
        Ok(change)
    })
    .await?;
    let changes = changes.into_iter().filter(|change| change.current.is_some() || change.retained.is_some()).collect();
    let prepared = Preparation { storage, identity, project: operator.project, engines, bound };
    Ok((Rollback { backend, environment: environment.clone(), current, active, ingress, target, revision, basis, changes, completed: false }, Some(prepared)))
}

pub(super) fn stops_before(current: Option<&ContainerInspectResponse>, retained: Option<&ContainerInspectResponse>) -> bool {
    current.zip(retained).is_some_and(|(current, retained)| must_stop_before(current, retained))
}

pub(super) async fn observe(change: &Change, docker: &Docker, project: &Project) -> Result<(String, Option<ContainerInspectResponse>, Option<ContainerInspectResponse>), DeploymentError> {
    let Change { slot: Slot { process, replica, .. }, current, retained, .. } = change;
    let name = process_name(project, process.app.name(), &process.process, *replica);
    let process = process.hostname().to_string();
    let held = async |id: &str| historical(docker, project, &name, &process, id).await;
    let (live, previous, named) = tokio::join!(OptionFuture::from(current.as_deref().map(held)), OptionFuture::from(retained.as_deref().map(held)), docker.container(&name));
    if let Some(container) = named?
        && ![current, retained].into_iter().any(|id| id.is_some() && *id == container.id)
    {
        return Err(DockerError::from(Conflict { name, owner: ConflictOwner::Container(container.id) }).into());
    }
    let previous = previous.transpose()?.flatten();
    if let Some(id) = retained.as_ref().filter(|_| previous.is_none()) {
        return Err(DockerError::Missing { subject: id.clone() }.into());
    }
    Ok((name, live.transpose()?.flatten(), previous))
}

async fn historical(docker: &Docker, project: &Project, name: &str, process: &str, id: &str) -> Result<Option<ContainerInspectResponse>, DockerError> {
    let Some(held) = docker.container(id).await? else { return Ok(None) };
    let labels = labels(&held);
    let owned = held.id.as_deref() == Some(id)
        && project.owns(labels)
        && labelled(labels, Label::Session).is_none()
        && labelled(labels, Label::Name) == Some(name)
        && labelled(labels, WorkloadLabel::Application) == Some(process)
        && held.image.as_ref().is_some_and(|image| !image.is_empty())
        && held.host_config.as_ref().is_some_and(|host| host.auto_remove != Some(true));
    owned.ok_or_else(|| Conflict { name: name.to_owned(), owner: ConflictOwner::Container(held.id.clone()) })?;
    Ok(Some(held))
}

pub(super) async fn gathered<'name, T, U>(
    items: impl IntoIterator<Item = (&'name Name, T)>,
    bound: NonZero<usize>,
    operation: impl AsyncFn(&'name Name, T) -> Result<U, DeploymentError>,
) -> Result<Vec<U>, DeploymentError> {
    let answered = stream::iter(items).map(async |(name, item)| operation(name, item).await.map_err(|error| (name.clone(), error))).buffered(bound.get()).collect::<Vec<_>>().await;
    let (found, failed): (_, Vec<_>) = answered.into_iter().partition_result();
    DeploymentError::each(Segment::Machine, failed).map(|()| found)
}

pub(super) fn engine<'engines>(engines: &'engines BTreeMap<Name, Docker>, name: &Name) -> Result<&'engines Docker, RestoreError> {
    engines.get(name).ok_or_else(|| RestoreError::MissingMachine(name.clone()))
}
