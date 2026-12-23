use core::fmt;
use core::num::NonZero;
use std::io;
use std::path::{Path, PathBuf};

use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, ProcessReference};
use zirbana_docker::containers::is_running;
use zirbana_docker::projects::replacement::must_stop_before;
use zirbana_docker::{Docker, DockerError};
use zirbana_state::environment::StateBasis;
use zirbana_state::errors::StateFailure;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationTarget, Revision};

use self::history::{evidence, ingress_dispatched};
use self::preparation::{engine, gathered, observe, prepare, stops_before};
use crate::DeploymentError;
use crate::host::{Host, Run, released};

// --- [MODULES] -------------------------------------------------------------------------

mod history;
mod preparation;

// --- [TYPES] ---------------------------------------------------------------------------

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

    pub async fn restore(self, run: &mut Run, document: &Document, host: &Host) -> Result<Self, DeploymentError> {
        let (fresh, prepared) = run.bounded(async || prepare(document, &self.environment, host, Some(self.target.id), Some(self.revision)).await).await?;
        let Some(prepared) = prepared else {
            let same = |plan: &Self| (plan.backend.clone(), plan.environment.clone(), plan.active, plan.target, plan.revision);
            return (same(&fresh) == same(&self)).then_some(fresh).ok_or_else(|| RestoreError::Changed(self.environment.clone()).into());
        };
        (fresh == self).ok_or_else(|| RestoreError::Changed(self.environment.clone()))?;
        let store = &prepared.storage;
        let holder = host.claimant(format_args!("rollback {}", self.environment))?;
        let mut claim = store.open(&self.environment, &holder).await?;
        let done = run
            .bounded(async || {
                claim.require_basis(self.basis).await?;
                let observed = gathered(self.changes.iter().map(|change| (change.slot.machine.name(), change)), prepared.bound, async |machine, change| {
                    let docker = engine(&prepared.engines, machine)?;
                    let (name, current, retained) = observe(change, docker, &prepared.project).await?;
                    (change.stop_first || !stops_before(current.as_ref(), retained.as_ref())).then_some(()).ok_or_else(|| RestoreError::Stale(Box::new(change.slot.clone())))?;
                    Ok((change, docker, name, current, retained))
                })
                .await?;
                let guard = evidence(claim.state(), self.current)?.clone();
                let direction = NativeReceipt::Rollback { from: self.active, to: self.target };
                let operation = claim
                    .update(|draft| {
                        let now = Timestamp::now();
                        let release = draft.begin_release(prepared.identity.clone(), OperationAction::Rollback, Some(direction), now)?;
                        self.changes.iter().try_for_each(|change| draft.journal_mut().intend(&change.operation(self.revision), now, Some(change.slot.machine.clone())).map(drop))?;
                        Ok::<_, StateFailure>(release)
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
                Ok(())
            })
            .await;
        released(claim, done).await?;
        Ok(Self { completed: true, ..self })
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

impl Change {
    fn operation(&self, revision: Revision) -> OperationId {
        let Slot { machine, process: ProcessReference { app, process }, replica } = &self.slot;
        let target = OperationTarget::Process { machine: machine.clone(), app: app.clone(), process: process.clone(), replica: *replica };
        let action = self.retained.as_ref().map_or(OperationAction::Retain, |_| OperationAction::Apply);
        OperationId { revision, target, action }
    }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn plan(run: &mut Run, document: &Document, environment: &Name, host: &Host, requested: Option<Uuid>) -> Result<Rollback, DeploymentError> {
    run.bounded(async || prepare(document, environment, host, requested, None).await.map(|(plan, _)| plan)).await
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
