use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use bollard::models::ContainerInspectResponse;
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::image::Digest;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::app::process::Ready;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, ProcessReference};
use zirbana_docker::containers::{is_running, labels};
use zirbana_docker::projects::replacement::must_stop_before;
use zirbana_docker::{Conflict, ConflictOwner, Docker, DockerError, Label, Project};
use zirbana_state::environment::{ClaimStore, DeploymentIdentity, Snapshot, StateBasis};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::Revision;

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::application::process::process_name;
use crate::host::{Host, Run, processors, released};
use crate::inventory::access_inputs;
use crate::machines::connections::Connections;
use crate::ownership::{WorkloadLabel, labelled, project};
use crate::remote::{environment_store, server};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rollback {
    backend: Name,
    environment: Name,
    current: Revision,
    active: Revision,
    ingress: Revision,
    target: Revision,
    revision: Revision,
    basis: StateBasis,
    changes: Vec<Change>,
    completed: bool,
}

struct Prepared {
    storage: ClaimStore,
    identity: DeploymentIdentity,
    project: Project,
    engines: BTreeMap<Name, Docker>,
    within: Duration,
    bound: NonZero<usize>,
}

impl fmt::Debug for Prepared {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Prepared").field("machines", &self.engines.keys()).finish_non_exhaustive() }
}

#[derive(Debug, Clone, PartialOrd, Ord, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{machine}/{}{}", process.hostname(), replica.iter().format_with("", |index, write| write(&format_args!(".{index}"))))]
pub struct Slot {
    pub machine: Id<{ Kind::Machine }>,
    #[serde(flatten)]
    pub process: ProcessReference,
    pub replica: Option<NonZero<usize>>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub slot: Slot,
    pub current: Option<String>,
    pub retained: Option<String>,
    pub stop_first: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    #[error("the environment has no applied release")]
    Unapplied,
    #[error("there is no earlier retained release")]
    NoHistory,
    #[error("release {0} is absent from retained history")]
    UnknownRevision(Uuid),
    #[error("release {0} changed infrastructure or has no evidence that it stayed compatible")]
    Infrastructure(Revision),
    #[error("{0} may have changed data or produced external effects that require recovery")]
    Work(Box<OperationId>),
    #[error("release {0} has unfinished work")]
    Pending(Revision),
    #[error("rollback to {0} is unfinished")]
    InProgress(Revision),
    #[error("{0} changed after observation")]
    Stale(Box<Slot>),
    #[error("required machine {0} is absent from the environment")]
    MissingMachine(Name),
    #[error("the saved rollback for {0} no longer agrees with the deployment")]
    Changed(Name),
    #[error("could not read rollback plan {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("could not write rollback plan {}", path.display())]
    Save {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl From<RestoreError> for DeploymentError {
    fn from(error: RestoreError) -> Self { Self::Rollback(Box::new(error)) }
}

// --- [PLANNING] ------------------------------------------------------------------------

pub async fn plan(run: &mut Run, document: &Document, environment: &Name, host: &Host, requested: Option<Uuid>) -> Result<Rollback, DeploymentError> {
    run.bounded(async || prepare(document, environment, host, requested, None).await.map(|(plan, _)| plan)).await
}

async fn prepare(document: &Document, environment: &Name, host: &Host, requested: Option<Uuid>, proposed: Option<Revision>) -> Result<(Rollback, Option<Prepared>), DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let (held, native) = access_inputs(document, named, host).await;
    let storage = environment_store(document, host, &held).await?;
    let store = &storage;
    let observed = store.inspect(environment).await?;
    let state = observed.state.ok_or(RestoreError::Unapplied)?;
    let current = state.applied().ok_or(RestoreError::Unapplied)?.revision;
    let basis = state.basis()?;
    let backend = document.backend.clone();
    if let Some((from, to)) = history(&state, current).filter(|(_, to)| state.pending().is_none() && requested.is_none_or(|wanted| wanted == to.id || wanted == current.id)) {
        return Ok((
            Rollback { backend, environment: environment.clone(), current: from, active: from, ingress: from, target: to, revision: current, basis, changes: Vec::new(), completed: true },
            None,
        ));
    }
    let fresh = || proposed.unwrap_or_else(|| Revision::new(host.started));
    let choose = || {
        observed
            .revisions
            .iter()
            .copied()
            .skip_while(|candidate| *candidate != current)
            .skip(1)
            .find(|candidate| requested.is_none_or(|wanted| wanted == candidate.id))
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
    let prior = store.revision(environment, target).await?.ok_or(RestoreError::UnknownRevision(target.id))?;
    let identity =
        prior.applied().filter(|identity| identity.revision == target).map(|identity| DeploymentIdentity { revision, ..identity.clone() }).ok_or(RestoreError::UnknownRevision(target.id))?;
    let crossed = observed.revisions.into_iter().skip_while(|intervening| *intervening != current).take_while(|intervening| *intervening != target).collect::<Vec<_>>();
    let guard = evidence(&state, current)?;
    for &intervening in crossed.iter().filter(|&&intervening| intervening != current) {
        (guard == evidence(&state, intervening)?).then_some(()).ok_or(RestoreError::Infrastructure(intervening))?;
    }
    (guard == evidence(&prior, target)?).then_some(()).ok_or(RestoreError::Infrastructure(target))?;
    if let Some((id, _)) = state.journal().iter().find(|(id, entry)| {
        (crossed.contains(&id.revision) || active != current && id.revision == active)
            && matches!(id.target, OperationTarget::Task { .. } | OperationTarget::Seed { .. })
            && !entry.receipts().is_empty()
    }) {
        return Err(RestoreError::Work(Box::new(id.clone())).into());
    }
    if let Some((id, _)) = state.journal().iter().find(|(id, entry)| match (&id.target, id.action, entry.outcome()) {
        (OperationTarget::Ingress(_) | OperationTarget::Route(_) | OperationTarget::Tunnel { .. }, _, None) => id.revision != revision,
        (OperationTarget::Ingress(_), OperationAction::Publish | OperationAction::Drain, Some(OperationOutcome::Rejected { .. })) => id.revision == revision,
        _ => false,
    }) {
        let machine = match &id.target {
            OperationTarget::Ingress(owner) => owner.name(),
            _ => environment,
        };
        let reason = if id.revision == revision { format!("{} was rejected and cannot complete rollback", id.target) } else { format!("{} requires repair before rollback", id.target) };
        return Err(DeploymentError::Unsupported { target: machine.clone(), reason });
    }
    let ingress = crate::ingress::rollback_source(environment, &state, current, active)?;
    let ingress_hosts = crate::ingress::rollback_machines(&state, ingress, target)?;
    let mut running = workloads(&state, current);
    if active != current {
        running.extend(workloads(&state, active));
    }
    let retained = workloads(&prior, target);
    let unsettled = (active != current).then(|| state.journal().for_revision(active)).into_iter().flatten().filter_map(|(id, operation)| operation.outcome().is_none().then(|| slot(id)).flatten());
    let slots = running.keys().chain(retained.keys()).cloned().chain(unsettled).collect::<BTreeSet<_>>();
    let required = slots.iter().map(|slot| slot.machine.name()).chain(&ingress_hosts).collect::<BTreeSet<_>>();
    let project = project(&document.backend, environment);
    let bound = processors()?;
    let accounts = Accounts::new(&held.names, native);
    let machines = named.machines.iter().filter(|machine| machine.uses_ssh()).map(|machine| (machine.id.name(), machine)).collect::<BTreeMap<_, _>>();
    let connections = Connections::new(&project, named, &accounts, &held.names);
    let engines = gathered(required.into_iter().map(|name| (name, ())), bound, async |name, ()| {
        let machine = machines.get(name).ok_or_else(|| RestoreError::MissingMachine(name.clone()))?;
        let connection = server::observe(&connections, machine, &state).await?.connected(name)?;
        Ok((name.clone(), Docker::connect(zirbana_docker::Host::from(&connection))?))
    })
    .await?
    .into_iter()
    .collect();
    let changes = gathered(slots.iter().map(|slot| (slot.machine.name(), slot)), bound, async |machine, slot| {
        let mut change = Change { slot: slot.clone(), current: running.get(slot).cloned(), retained: retained.get(slot).cloned(), stop_first: false };
        let (_, live, previous) = change.observed(engine(&engines, machine)?, &project).await?;
        change.stop_first = stops_before(live.as_ref(), previous.as_ref());
        Ok(change)
    })
    .await?;
    let changes = changes.into_iter().filter(|change| change.current.is_some() || change.retained.is_some()).collect();
    let prepared = Prepared { storage, identity, project, engines, within: document.timeout.unwrap_or_else(Ready::within).into(), bound };
    Ok((Rollback { backend, environment: environment.clone(), current, active, ingress, target, revision, basis, changes, completed: false }, Some(prepared)))
}

fn history(state: &Snapshot, revision: Revision) -> Option<(Revision, Revision)> {
    state.journal().get(&transition(revision))?.receipts().iter().find_map(|receipt| match receipt {
        NativeReceipt::Rollback { from, to } => Some((*from, *to)),
        _ => None,
    })
}

const fn transition(revision: Revision) -> OperationId { OperationId { revision, target: OperationTarget::Release, action: OperationAction::Rollback } }

fn evidence(state: &Snapshot, revision: Revision) -> Result<&Digest, RestoreError> { guard(state, revision, true).ok_or(RestoreError::Infrastructure(revision)) }

fn guard(state: &Snapshot, revision: Revision, applied_only: bool) -> Option<&Digest> {
    state
        .journal()
        .for_revision(revision)
        .filter(|(id, operation)| id.target == OperationTarget::Release && (!applied_only || operation.outcome() == Some(&OperationOutcome::Applied)))
        .flat_map(|(_, operation)| operation.receipts())
        .find_map(|receipt| match receipt {
            NativeReceipt::ReleaseGuard { digest } => Some(digest),
            _ => None,
        })
}

fn stops_before(current: Option<&ContainerInspectResponse>, retained: Option<&ContainerInspectResponse>) -> bool {
    current.zip(retained).is_some_and(|(current, retained)| must_stop_before(current, retained))
}

async fn historical(docker: &Docker, project: &Project, name: &str, process: &str, id: &str) -> Result<ContainerInspectResponse, DockerError> {
    let held = docker.container(id).await?.ok_or_else(|| DockerError::Missing { subject: id.to_owned() })?;
    let labels = labels(&held);
    let owned = held.id.as_deref() == Some(id)
        && project.owns(labels)
        && labelled(labels, Label::Session).is_none()
        && labelled(labels, Label::Name) == Some(name)
        && labelled(labels, WorkloadLabel::Application) == Some(process)
        && held.image.as_ref().is_some_and(|image| !image.is_empty())
        && held.host_config.as_ref().is_some_and(|host| host.auto_remove != Some(true));
    owned.ok_or_else(|| Conflict { name: name.to_owned(), owner: ConflictOwner::Container(held.id.clone()) })?;
    Ok(held)
}

fn ingress_dispatched(state: &Snapshot, revision: Revision) -> bool {
    state.journal().for_revision(revision).any(|(id, entry)| matches!(id.target, OperationTarget::Ingress(_)) && (!entry.receipts().is_empty() || entry.outcome().is_some()))
}

async fn undo_restaged(restaged: &[(&Name, &Docker, &str, Option<&str>)], bound: NonZero<usize>) -> Result<(), DeploymentError> {
    gathered(restaged.iter().map(|&(machine, docker, prior, stopped)| (machine, (docker, prior, stopped))), bound, async |_, (docker, prior, stopped)| {
        docker.stop(prior).await?;
        if let Some(id) = stopped {
            docker.api().start_container(id, None).await.map_err(DockerError::from)?;
        }
        Ok(())
    })
    .await
    .map(drop)
}

fn slot(id: &OperationId) -> Option<Slot> {
    match &id.target {
        OperationTarget::Process { machine, app, process, replica } =>
            Some(Slot { machine: machine.clone(), process: ProcessReference { app: app.clone(), process: process.clone() }, replica: *replica }),
        _ => None,
    }
}

fn workloads(state: &Snapshot, revision: Revision) -> BTreeMap<Slot, String> {
    state
        .journal()
        .for_revision(revision)
        .filter_map(|(id, operation)| match (&id.target, id.action, operation.receipts().last(), operation.outcome()) {
            (_, OperationAction::Apply, Some(NativeReceipt::Process { id: physical, .. }), Some(OperationOutcome::Applied)) => slot(id).map(|slot| (slot, physical.clone())),
            _ => None,
        })
        .collect()
}

async fn gathered<'name, T, U>(
    items: impl IntoIterator<Item = (&'name Name, T)>,
    bound: NonZero<usize>,
    operation: impl AsyncFn(&'name Name, T) -> Result<U, DeploymentError>,
) -> Result<Vec<U>, DeploymentError> {
    let answered = stream::iter(items).map(async |(name, item)| operation(name, item).await.map_err(|error| (name.clone(), error))).buffered(bound.get()).collect::<Vec<_>>().await;
    let (found, failed) = answered.into_iter().partition_result();
    NEVec::try_from_vec(failed).map_or(Ok(found), |failed| Err(DeploymentError::Machines(failed)))
}

fn engine<'engines>(engines: &'engines BTreeMap<Name, Docker>, name: &Name) -> Result<&'engines Docker, RestoreError> { engines.get(name).ok_or_else(|| RestoreError::MissingMachine(name.clone())) }

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Change {
    fn operation(&self, revision: Revision) -> OperationId {
        let Slot { machine, process: ProcessReference { app, process }, replica } = &self.slot;
        let target = OperationTarget::Process { machine: machine.clone(), app: app.clone(), process: process.clone(), replica: *replica };
        let action = self.retained.as_ref().map_or(OperationAction::Retain, |_| OperationAction::Apply);
        OperationId { revision, target, action }
    }

    async fn observed(&self, docker: &Docker, project: &Project) -> Result<(String, Option<ContainerInspectResponse>, Option<ContainerInspectResponse>), DeploymentError> {
        let Slot { process, replica, .. } = &self.slot;
        let name = process_name(project, process.app.name(), &process.process, *replica);
        let process = process.hostname().to_string();
        let held = async |id: &str| historical(docker, project, &name, &process, id).await;
        let (current, retained, named) =
            futures::future::join3(OptionFuture::from(self.current.as_deref().map(held)), OptionFuture::from(self.retained.as_deref().map(held)), docker.container(&name)).await;
        if let Some(container) = named?
            && ![self.current.as_deref(), self.retained.as_deref()].iter().any(|id| id.is_some() && *id == container.id.as_deref())
        {
            return Err(DockerError::from(Conflict { name, owner: ConflictOwner::Container(container.id) }).into());
        }
        Ok((name, current.transpose()?, retained.transpose()?))
    }
}

#[derive(Debug, Serialize)]
pub struct Restored {
    pub plan: Rollback,
    pub revision: Revision,
}

impl fmt::Display for Restored {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { writeln!(out, "Restored release {} as {}", self.plan.target(), self.revision) }
}

impl Rollback {
    pub async fn load(path: &Path) -> Result<Self, DeploymentError> {
        let read = |source| RestoreError::Read { path: path.to_owned(), source };
        let bytes = fs_err::tokio::read(path).await.map_err(read)?;
        Ok(zirbana::decoding::read(&bytes).map_err(|source| read(io::Error::other(source)))?)
    }

    pub fn save(&self, path: &Path) -> Result<(), DeploymentError> {
        let write = |source| RestoreError::Save { path: path.to_owned(), source };
        let contents = serde_json::to_vec_pretty(self).map_err(|error| write(io::Error::from(error)))?;
        Ok(zirbana_filesystem::replace(path, 0o600, contents.as_slice()).map_err(write)?)
    }

    #[must_use]
    pub const fn target(&self) -> Revision { self.target }

    #[must_use]
    pub const fn changes(&self) -> &[Change] { self.changes.as_slice() }

    pub async fn restore(self, run: &mut Run, document: &Document, host: &Host) -> Result<Restored, DeploymentError> {
        let revision = Box::pin(self.apply(run, document, host)).await?;
        Ok(Restored { plan: self, revision })
    }

    async fn apply(&self, run: &mut Run, document: &Document, host: &Host) -> Result<Revision, DeploymentError> {
        let (fresh, prepared) = run.bounded(async || prepare(document, &self.environment, host, Some(self.target.id), Some(self.revision)).await).await?;
        if prepared.is_none()
            && fresh.completed
            && fresh.backend == self.backend
            && fresh.environment == self.environment
            && fresh.active == self.active
            && fresh.target == self.target
            && fresh.revision == self.revision
        {
            return Ok(self.revision);
        }
        (fresh == *self).ok_or_else(|| RestoreError::Changed(self.environment.clone()))?;
        let Some(prepared) = prepared else { return Ok(self.revision) };
        let store = &prepared.storage;
        let holder = host.claimant(format_args!("rollback {}", self.environment))?;
        let mut claim = store.open(&self.environment, &holder).await?;
        let done = run
            .bounded(async || {
                claim.require_basis(self.basis).await?;
                let observed = gathered(self.changes.iter().map(|change| (change.slot.machine.name(), change)), prepared.bound, async |machine, change| {
                    let docker = engine(&prepared.engines, machine)?;
                    let (name, current, retained) = change.observed(docker, &prepared.project).await?;
                    (change.stop_first || !stops_before(current.as_ref(), retained.as_ref())).then_some(()).ok_or_else(|| RestoreError::Stale(Box::new(change.slot.clone())))?;
                    Ok((change, docker, name, current, retained))
                })
                .await?;
                let guard = evidence(claim.state(), self.current)?.clone();
                let direction = NativeReceipt::Rollback { from: self.active, to: self.target };
                let operation = claim
                    .update(|draft| {
                        let now = Timestamp::now();
                        if self.active != self.current && draft.pending().is_some_and(|pending| pending.revision == self.active) {
                            let previous = OperationId { revision: self.active, target: OperationTarget::Release, action: OperationAction::Apply };
                            draft.journal_mut().finish(&previous, OperationOutcome::Rejected { reason: format!("restoring release {}", self.target) }, now)?;
                            draft.abandon_release();
                        }
                        let release = draft.begin_release(prepared.identity.clone(), OperationAction::Rollback, Some(direction), now)?;
                        self.changes.iter().try_for_each(|change| draft.journal_mut().intend(&change.operation(self.revision), now, Some(change.slot.machine.clone())).map(drop))?;
                        Ok::<_, zirbana_state::errors::StateFailure>(release)
                    })
                    .await?;
                let restaged = stream::iter(&observed)
                    .map(async |(change, docker, _, current, retained)| {
                        let machine = change.slot.machine.name();
                        match retained.as_ref() {
                            None => Ok(None),
                            Some(prior) => {
                                let stopped = current.as_ref().filter(|current| must_stop_before(current, prior)).and_then(|held| held.id.as_deref());
                                let started = !is_running(prior);
                                docker
                                    .switch_to_retained(&prepared.project, current.as_ref(), prior)
                                    .await
                                    .map(|()| (started || stopped.is_some()).then(|| prior.id.as_deref().map(|prior_id| (machine, *docker, prior_id, stopped))).flatten())
                                    .map_err(|error| (machine.clone(), DeploymentError::from(error)))
                            }
                        }
                    })
                    .buffered(prepared.bound.get())
                    .collect::<Vec<_>>()
                    .await;
                let (succeeded, failed): (Vec<_>, Vec<_>) = restaged.into_iter().partition_result();
                let rollback_undo = succeeded.into_iter().flatten().collect::<Vec<_>>();
                if let Some(failed) = NEVec::try_from_vec(failed) {
                    let undone = undo_restaged(&rollback_undo, prepared.bound).await;
                    return DeploymentError::cleaned(Err(DeploymentError::Machines(failed)), undone);
                }
                if let Err(error) = crate::ingress::rollback(&prepared.project, &prepared.engines, (self.ingress, self.target, self.revision), &mut claim, prepared.within).await {
                    let undone = if ingress_dispatched(claim.state(), self.revision) { Ok(()) } else { undo_restaged(&rollback_undo, prepared.bound).await };
                    return DeploymentError::cleaned(Err(error), undone);
                }
                for (change, docker, name, _, _) in observed {
                    let previous = change.current.as_ref().filter(|id| Some(*id) != change.retained.as_ref());
                    if let Some(previous) = previous {
                        docker.retain(&prepared.project, previous).await?;
                    }
                    if let Some(retained) = &change.retained {
                        docker.rename(retained, &name).await?;
                    }
                    let id = change.retained.as_ref().or(change.current.as_ref()).ok_or_else(|| RestoreError::Stale(Box::new(change.slot.clone())))?;
                    let entry = change.operation(self.revision);
                    claim.complete(&entry, NativeReceipt::Process { id: id.clone(), predecessor: previous.filter(|prior| *prior != id).cloned() }, Timestamp::now()).await?;
                }
                claim.update(|draft| draft.commit_release(&operation, guard, Timestamp::now())).await?;
                Ok(self.revision)
            })
            .await;
        released(claim, done).await
    }
}

impl fmt::Display for Rollback {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.completed {
            return writeln!(out, "Restored release {} as {}", self.target, self.revision);
        }
        writeln!(out, "Rollback {}.{} from {} to {}", self.backend, self.environment, self.active, self.target)?;
        for Change { slot, current, retained, stop_first } in &self.changes {
            match (current, retained) {
                (Some(current), Some(prior)) if current == prior => writeln!(out, "  {slot} keep {prior}")?,
                (Some(current), Some(prior)) if *stop_first => writeln!(out, "  {slot} stop {current}, then start {prior}. Service can be interrupted")?,
                (Some(current), Some(prior)) => writeln!(out, "  {slot} start {prior}, then retain {current} stopped")?,
                (None, Some(prior)) => writeln!(out, "  {slot} start {prior}")?,
                (Some(current), None) => writeln!(out, "  {slot} retain {current} stopped")?,
                (None, None) => (),
            }
        }
        writeln!(out, "This restores retained process configuration and images. Database and external effects require their own recovery.")
    }
}
