use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::image::Digest;
use serde::Serialize;
use uuid::Uuid;
use zirbana_docker::endpoint::{Docker, dialed};
use zirbana_docker::error::{DockerError, Held, Holder};
use zirbana_docker::project::{Project, project};
use zirbana_docker::rollout::inspect_container;
use zirbana_document::definition::Document;
use zirbana_document::identity::{Id, Kind, ProcessReference};
use zirbana_document::names::Name;
use zirbana_document::process::Ready;
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{DeploymentIdentity, EnvironmentState, StateBasis};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::account::Accounts;

use crate::application::replacement::{historical, interrupts, renamed, restage, retain};
use crate::application::process::process_name;
use crate::host::{Host, Run, processors};
use crate::inventory::access_inputs;
use crate::remote::{Storage, server};
use crate::error::DeploymentError;
use crate::host::released;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rollback {
    backend: Name,
    environment: Name,
    current: Revision,
    target: Revision,
    revision: Revision,
    basis: StateBasis,
    changes: Vec<Change>,
    #[serde(rename = "completed", serialize_with = "completion")]
    prepared: Option<Prepared>,
}

struct Prepared {
    storage: Storage,
    claim: zirbana_state::bucket::Holder,
    identity: DeploymentIdentity,
    project: Project,
    engines: BTreeMap<Name, Docker>,
    within: Duration,
    bound: NonZero<usize>,
}

impl fmt::Debug for Prepared {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Prepared").field("machines", &self.engines.keys()).finish_non_exhaustive() }
}

#[expect(clippy::ref_option, reason = "serde passes the field by reference")]
fn completion<S: serde::Serializer>(prepared: &Option<Prepared>, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_bool(prepared.is_none()) }

#[derive(Debug, Clone, PartialOrd, Ord, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{machine}/{}{}", process.hostname(), replica.iter().format_with("", |index, write| write(&format_args!(".{index}"))))]
pub struct Slot {
    pub machine: Id<{ Kind::Machine }>,
    #[serde(flatten)]
    pub process: ProcessReference,
    pub replica: Option<NonZero<usize>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub slot: Slot,
    pub current: Option<String>,
    pub retained: Option<String>,
    pub stop_first: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum RollbackError {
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
}

impl From<RollbackError> for DeploymentError {
    fn from(error: RollbackError) -> Self { Self::Rollback(Box::new(error)) }
}

// --- [PLANNING] ------------------------------------------------------------------------

pub async fn plan(document: &Document, environment: &Name, host: &Host, requested: Option<Uuid>) -> Result<Rollback, DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let (held, native) = access_inputs(document, named, host).await;
    let storage = Storage::load(document, host, &held).await?;
    let store = storage.at(&document.backend);
    let observed = store.inspect(environment).await?;
    let state = observed.state.ok_or(RollbackError::Unapplied)?;
    let current = state.applied.as_ref().ok_or(RollbackError::Unapplied)?.revision;
    let basis = state.basis()?;
    let backend = document.backend.clone();
    let plan = |current, target, revision, changes, prepared| Rollback { backend, environment: environment.clone(), current, target, revision, basis, changes, prepared };
    if let Some((from, to)) = history(&state, current).filter(|(_, to)| state.pending.is_none() && requested.is_none_or(|wanted| wanted == to.id || wanted == current.id)) {
        return Ok(plan(from, to, current, Vec::new(), None));
    }
    let mut retained = observed.revisions.iter().copied().skip_while(|revision| *revision != current).skip(1);
    let (target, revision) = match &state.pending {
        Some(pending) => {
            let (_, to) = history(&state, pending.revision).filter(|(from, _)| *from == current).ok_or(RollbackError::Pending(pending.revision))?;
            requested.is_none_or(|wanted| wanted == to.id).then_some((to, pending.revision)).ok_or(RollbackError::InProgress(to))?
        }
        None => {
            let target = retained.find(|revision| requested.is_none_or(|wanted| wanted == revision.id)).ok_or_else(|| requested.map_or(RollbackError::NoHistory, RollbackError::UnknownRevision))?;
            (target, Revision::new(host.started))
        }
    };
    let prior = store.revision(environment, target).await?.ok_or(RollbackError::UnknownRevision(target.id))?;
    let identity =
        prior.applied.as_ref().filter(|identity| identity.revision == target).map(|identity| DeploymentIdentity { revision, ..identity.clone() }).ok_or(RollbackError::UnknownRevision(target.id))?;
    let crossed = observed.revisions.into_iter().skip_while(|revision| *revision != current).take_while(|revision| *revision != target).collect::<Vec<_>>();
    let guard = evidence(&state, current)?;
    for &revision in crossed.iter().filter(|&&revision| revision != current) {
        (guard == evidence(&state, revision)?).then_some(()).ok_or(RollbackError::Infrastructure(revision))?;
    }
    (guard == evidence(&prior, target)?).then_some(()).ok_or(RollbackError::Infrastructure(target))?;
    if let Some((id, _)) =
        state.journal().iter().find(|(id, entry)| crossed.contains(&id.revision) && matches!(id.target, OperationTarget::Task { .. } | OperationTarget::Seed { .. }) && !entry.receipts().is_empty())
    {
        return Err(RollbackError::Work(Box::new(id.clone())).into());
    }
    let ingress = crate::ingress::rollback_machines(&state, current, target)?;
    let (running, retained) = (workloads(&state, current), workloads(&prior, target));
    let slots = running.keys().chain(retained.keys()).collect::<BTreeSet<_>>();
    let required = slots.iter().map(|slot| slot.machine.name()).chain(&ingress).collect::<BTreeSet<_>>();
    let project = project(&document.backend, environment);
    let bound = processors()?;
    let accounts = Accounts::new(&held.names, native);
    let machines = named.machines.iter().filter(|machine| machine.uses_ssh()).map(|machine| (machine.id.name(), machine)).collect::<BTreeMap<_, _>>();
    let engines = gathered(required.into_iter().map(|name| (name, ())), bound, async |name, ()| {
        let machine = machines.get(name).ok_or_else(|| RollbackError::MissingMachine(name.clone()))?;
        let connection = server::observe(&project, machine, &accounts, &held.names, &state).await?.connected(name)?;
        Ok((name.clone(), dialed(&connection)?))
    })
    .await?
    .into_iter()
    .collect();
    let changes = gathered(slots.into_iter().map(|slot| (slot.machine.name(), slot)), bound, async |machine, slot| {
        let mut change = Change { slot: slot.clone(), current: running.get(slot).cloned(), retained: retained.get(slot).cloned(), stop_first: false };
        let (_, current, retained) = change.observed(engine(&engines, machine)?, &project).await?;
        change.stop_first = interrupts(current.as_ref(), retained.as_ref());
        Ok(change)
    })
    .await?;
    let claim = host.claimant(format_args!("rollback {environment}"))?;
    let prepared = Prepared { storage, claim, identity, project, engines, within: document.timeout.unwrap_or_else(Ready::within).into(), bound };
    Ok(plan(current, target, revision, changes, Some(prepared)))
}

fn history(state: &EnvironmentState, revision: Revision) -> Option<(Revision, Revision)> {
    state.journal().get(&transition(revision))?.receipts().iter().find_map(|receipt| match receipt {
        NativeReceipt::Rollback { from, to } => Some((*from, *to)),
        _ => None,
    })
}

fn transition(revision: Revision) -> OperationId { OperationId { revision, target: OperationTarget::Release, action: OperationAction::Rollback } }

fn evidence(state: &EnvironmentState, revision: Revision) -> Result<&Digest, RollbackError> {
    state
        .journal()
        .iter()
        .filter(|(id, operation)| id.revision == revision && id.target == OperationTarget::Release && operation.outcome() == Some(&OperationOutcome::Applied))
        .flat_map(|(_, operation)| operation.receipts())
        .find_map(|receipt| match receipt {
            NativeReceipt::ReleaseGuard { digest } => Some(digest),
            _ => None,
        })
        .ok_or(RollbackError::Infrastructure(revision))
}

fn workloads(state: &EnvironmentState, revision: Revision) -> BTreeMap<Slot, String> {
    state
        .journal()
        .iter()
        .filter_map(|(id, operation)| match (&id.target, id.action, operation.receipts().last(), operation.outcome()) {
            (OperationTarget::Process { machine, app, process, replica }, OperationAction::Apply, Some(NativeReceipt::Process { id: physical, .. }), Some(OperationOutcome::Applied))
                if id.revision == revision =>
                Some((Slot { machine: machine.clone(), process: ProcessReference { app: app.clone(), process: process.clone() }, replica: *replica }, physical.clone())),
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

fn engine<'engines>(engines: &'engines BTreeMap<Name, Docker>, name: &Name) -> Result<&'engines Docker, RollbackError> { engines.get(name).ok_or_else(|| RollbackError::MissingMachine(name.clone())) }

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Change {
    fn operation(&self, revision: Revision) -> OperationId {
        let Slot { machine, process: ProcessReference { app, process }, replica } = &self.slot;
        let target = OperationTarget::Process { machine: machine.clone(), app: app.clone(), process: process.clone(), replica: *replica };
        let action = self.retained.as_ref().map_or(OperationAction::Retain, |_| OperationAction::Apply);
        OperationId { revision, target, action }
    }

    async fn observed(
        &self,
        docker: &Docker,
        project: &Project,
    ) -> Result<(String, Option<bollard::models::ContainerInspectResponse>, Option<bollard::models::ContainerInspectResponse>), DeploymentError> {
        let Slot { process, replica, .. } = &self.slot;
        let name = process_name(project, process.app.name(), &process.process, *replica);
        let process = process.hostname().to_string();
        let held = async |id: &str| historical(docker, project, &name, &process, id).await;
        let (current, retained, named) =
            futures::future::join3(OptionFuture::from(self.current.as_deref().map(held)), OptionFuture::from(self.retained.as_deref().map(held)), inspect_container(docker, &name)).await;
        if let Some(container) = named?
            && ![self.current.as_deref(), self.retained.as_deref()].iter().any(|id| id.is_some() && *id == container.id.as_deref())
        {
            return Err(DockerError::Held(nev![Held { name, holder: Holder::Container(container.id) }]).into());
        }
        Ok((name, current.transpose()?, retained.transpose()?))
    }
}

impl Rollback {
    #[must_use]
    pub const fn target(&self) -> Revision { self.target }

    #[must_use]
    pub const fn changes(&self) -> &[Change] { self.changes.as_slice() }

    pub async fn apply(&self, run: &mut Run) -> Result<Revision, DeploymentError> {
        let Some(prepared) = &self.prepared else { return Ok(self.revision) };
        let store = prepared.storage.at(&self.backend);
        let (mut state, mut lock) = store.open(&self.environment, &prepared.claim).await?;
        let done = run
            .bounded(async || {
                lock.require_basis(self.basis).await?;
                let observed = gathered(self.changes.iter().map(|change| (change.slot.machine.name(), change)), prepared.bound, async |machine, change| {
                    let docker = engine(&prepared.engines, machine)?;
                    let (name, current, retained) = change.observed(docker, &prepared.project).await?;
                    (change.stop_first || !interrupts(current.as_ref(), retained.as_ref())).then_some(()).ok_or_else(|| RollbackError::Stale(Box::new(change.slot.clone())))?;
                    Ok((change, docker, name, current, retained))
                })
                .await?;
                let guard = evidence(&state, self.current)?.clone();
                let direction = NativeReceipt::Rollback { from: self.current, to: self.target };
                let identity = prepared.identity.clone();
                let operation = lock.begin_release(&mut state, identity.clone(), OperationAction::Rollback, Some(direction), Timestamp::now()).await?;
                for change in &self.changes {
                    lock.intend(&mut state, &change.operation(self.revision), Timestamp::now(), Some(change.slot.machine.clone())).await?;
                }
                gathered(observed.iter().map(|row| (row.0.slot.machine.name(), row)), prepared.bound, async |_, (_, docker, name, current, retained)| {
                    if let Some(retained) = retained {
                        restage(docker, current.as_ref(), retained, name).await?;
                    }
                    Ok(())
                })
                .await?;
                crate::ingress::rollback(&prepared.project, &prepared.engines, (self.current, self.target, self.revision), &mut state, &mut lock, prepared.within).await?;
                for (change, docker, name, _, _) in observed {
                    let previous = change.current.as_ref().filter(|id| Some(*id) != change.retained.as_ref());
                    if let Some(previous) = previous {
                        retain(docker, &prepared.project, previous).await?;
                    }
                    if let Some(retained) = &change.retained {
                        renamed(docker, retained, &name).await?;
                    }
                    let id = change.retained.as_ref().or(change.current.as_ref()).ok_or_else(|| RollbackError::Stale(Box::new(change.slot.clone())))?;
                    let entry = change.operation(self.revision);
                    lock.complete(&mut state, &entry, NativeReceipt::Process { id: id.clone(), predecessor: previous.filter(|prior| *prior != id).cloned() }, Timestamp::now()).await?;
                }
                lock.complete(&mut state, &operation, NativeReceipt::ReleaseGuard { digest: guard }, Timestamp::now()).await?;
                lock.applied(&mut state, identity).await?;
                Ok(self.revision)
            })
            .await;
        released(lock, done).await
    }
}

impl fmt::Display for Rollback {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.prepared.is_none() {
            return writeln!(out, "Restored release {} as {}", self.target, self.revision);
        }
        writeln!(out, "Rollback {}.{} from {} to {}", self.backend, self.environment, self.current, self.target)?;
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
