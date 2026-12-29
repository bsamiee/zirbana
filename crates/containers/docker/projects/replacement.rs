use core::{iter, mem::DropGuard};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::nonpoison::{Mutex, MutexGuard};

use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum};
use futures::future::{self, OptionFuture};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio_util::task::TaskTracker;

use self::records::{aside_name, retained_name};
use crate::client::Docker;
use crate::containers::{ContainerSpec, auto_removes, id_of, labels, name_of, status};
use crate::errors::{Conflict, ConflictOwner, DockerError, combine_failures};
use crate::{containers::comparison::Difference, projects::Namespace, projects::Project};

// --- [MODULES] -------------------------------------------------------------------------

mod installation;
mod occupancy;
mod records;
mod storage;

// --- [VALUES] --------------------------------------------------------------------------

static ABANDONED: Mutex<BTreeMap<(String, Namespace, String), TaskTracker>> = Mutex::new(BTreeMap::new());

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handover {
    Keep,
    Complete,
    Archive,
    RollBack,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Retention {
    #[default]
    Remove,
    Keep,
    KeepRunning,
}

impl Retention {
    pub(super) const fn handover(self) -> Handover {
        match self {
            Self::Remove => Handover::Complete,
            Self::Keep | Self::KeepRunning => Handover::Keep,
        }
    }

    pub(super) fn admits(self, succession: Succession, predecessor: &ContainerInspectResponse) -> bool {
        let can_stay = !auto_removes(predecessor.host_config.as_ref());
        match self {
            Self::Remove => true,
            Self::Keep => can_stay,
            Self::KeepRunning => can_stay && succession != Succession::InTurn,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub spec: ContainerSpec,
    pub predecessor: Option<String> = None,
    pub succession: Succession = Succession::Idle,
    pub reasons: Vec<Difference> = Vec::new(),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Installed(Handover),
    Kept,
    Leaving(Handover),
}

#[derive(Debug)]
pub(crate) struct Replacement {
    pub(crate) id: String,
    pub(crate) phase: Phase,
    pub(crate) successors: Vec<Record>,
    pub(crate) predecessors: Vec<Record>,
}

#[derive(Clone, Copy)]
enum Request {
    Recover,
    Settle(Handover),
    Plan(Handover),
}

enum Command<'state> {
    Rename(Vec<(&'state str, String)>),
    Reclaim(&'state [Record]),
    Attach(&'state Record),
    Drain(&'state Record),
    Retire(&'state Record),
    Remove(&'state Record),
    Revive(&'state [Record]),
}

impl Replacement {
    pub(crate) fn records(&self) -> impl Iterator<Item = &Record> { self.successors.iter().chain(&self.predecessors) }

    pub(crate) fn name(&self) -> &str { self.records().next().map_or(&self.id, |record| &record.name) }

    pub(crate) fn conflict(&self, owner: ConflictOwner) -> DockerError { Conflict { name: self.name().to_owned(), owner }.into() }

    fn includes(&self, id: &str) -> bool {
        let current = match self.successors.as_slice() {
            [] => self.predecessors.as_slice(),
            successors => successors,
        };
        current.iter().any(|record| record.id == id)
    }

    pub(crate) fn due(&self, asked: Option<Handover>) -> Result<Handover, DockerError> {
        match (self.phase, asked) {
            (Phase::Installed(next), None) => Ok(next),
            (Phase::Kept, None) => Ok(Handover::Keep),
            (Phase::Installed(_) | Phase::Kept, Some(asked)) => Ok(asked),
            (Phase::Leaving(begun), None)
            | (Phase::Leaving(begun @ Handover::RollBack), Some(Handover::RollBack))
            | (Phase::Leaving(begun @ (Handover::Complete | Handover::Archive)), Some(Handover::Complete | Handover::Archive)) => Ok(begun),
            (Phase::Leaving(_), Some(_)) => Err(self.conflict(ConflictOwner::Replacement)),
        }
    }

    pub(crate) const fn sides(&self, due: Handover) -> ([&[Record]; 2], &[Record]) {
        let (predecessors, successors) = (self.predecessors.as_slice(), self.successors.as_slice());
        match due {
            Handover::Keep => ([predecessors, successors], &[]),
            Handover::Complete | Handover::Archive => ([&[], successors], predecessors),
            Handover::RollBack => ([predecessors, &[]], successors),
        }
    }

    fn renamed(&self, role: Role, name: impl Fn(&Record) -> String) -> Command<'_> {
        Command::Rename(self.successors.iter().filter(|record| record.role == role).map(|record| (record.id.as_str(), name(record))).collect())
    }

    fn commands(&self, project: &Project, due: Handover) -> Vec<Command<'_>> {
        let installing = || self.renamed(Role::Incoming, |record| record.name.clone());
        let leaving = self.predecessors.iter().rev();
        match due {
            Handover::Keep => vec![installing()],
            Handover::Complete => iter::once(installing()).chain(leaving.flat_map(|former| [Command::Drain(former), Command::Retire(former)])).collect(),
            Handover::Archive => {
                let archiving = leaving.flat_map(|former| [Command::Drain(former), Command::Attach(former), Command::Rename(vec![(former.id.as_str(), retained_name(project, &former.id))])]);
                iter::once(installing()).chain(archiving).collect()
            }
            Handover::RollBack => {
                let withdrawing = self.renamed(Role::Installed, |record| aside_name(project, &self.id, Role::Withdrawn, record.position, &record.name));
                let returning = [withdrawing, Command::Reclaim(&self.predecessors)].into_iter().chain(self.predecessors.iter().map(Command::Attach));
                let (reviving, successors) = (Command::Revive(&self.predecessors), self.successors.iter().rev());
                match self.predecessors.as_slice() {
                    [] | [Record { role: Role::Serving, .. }] => {
                        let removing =
                            successors.flat_map(|record| matches!(record.role, Role::Installed | Role::Withdrawn).then_some(Command::Drain(record)).into_iter().chain([Command::Remove(record)]));
                        returning.chain([reviving]).chain(removing).collect()
                    }
                    _ => returning.chain(successors.map(Command::Remove)).chain([reviving]).collect(),
                }
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REPLACEMENTS]

impl Docker {
    async fn replacements_of(&self, project: &Project) -> Result<Vec<Replacement>, DockerError> {
        self.abandoned_finished(project).await?;
        self.read_replacements(project).await
    }

    pub async fn predecessors(&self, project: &Project, installed: &str) -> Result<Vec<String>, DockerError> {
        let replacements = self.replacements_of(project).await?;
        Ok(replacements.into_iter().filter(|replacement| replacement.includes(installed)).flat_map(|replacement| replacement.predecessors).map(|record| record.id).collect())
    }

    pub async fn replacements(&self, project: &Project) -> Result<BTreeSet<String>, DockerError> {
        Ok(self.replacements_of(project).await?.iter().filter(|replacement| replacement.phase != Phase::Kept).map(|replacement| replacement.name().to_owned()).collect())
    }

    pub async fn settle(&self, project: &Project, installed: &str, handover: Handover) -> Result<(), NEVec<DockerError>> {
        let settling = self.replacements_of(project).await?.into_iter().filter(|replacement| replacement.includes(installed));
        self.settle_each(project, settling.map(|replacement| (replacement, Request::Settle(handover))).collect()).await
    }

    pub async fn withdraw(&self, project: &Project, installed: &str) -> Result<(), NEVec<DockerError>> {
        let settling = self.replacements_of(project).await?.into_iter().filter(|replacement| replacement.includes(installed));
        match settling.map(|replacement| (replacement, Request::Settle(Handover::RollBack))).collect::<Vec<_>>() {
            settling if !settling.is_empty() => self.settle_each(project, settling).await,
            _ => match self.container(installed).await? {
                Some(current) if project.matches(labels(&current)) && current.id.as_deref() == Some(installed) => Ok(self.stop_and_remove(installed).await?),
                Some(foreign) => Err(DockerError::from(Conflict { name: installed.to_owned(), owner: ConflictOwner::Container(foreign.id) }).into()),
                None => Ok(()),
            },
        }
    }

    pub async fn recover_replacements(&self, project: &Project, is_selected: impl Fn(&str) -> bool) -> Result<(), NEVec<DockerError>> {
        self.finished().await;
        let selected = self.replacements_of(project).await?.into_iter().filter(|replacement| is_selected(replacement.name()));
        self.settle_each(project, selected.map(|replacement| (replacement, Request::Recover)).collect()).await
    }

    pub(super) async fn settle_planned(&self, project: &Project, planned: &BTreeMap<String, Handover>) -> Result<(), NEVec<DockerError>> {
        let settling = self.replacements_of(project).await?.into_iter().filter_map(|replacement| planned.get(&replacement.id).map(|due| (replacement, Request::Plan(*due))));
        self.settle_each(project, settling.collect()).await
    }

    pub async fn retain(&self, project: &Project, id: &str) -> Result<(), DockerError> {
        let current = self.container(id).await?.ok_or_else(|| DockerError::missing(id))?;
        let address = retained_name(project, id);
        let is_retainable = current.id.as_deref() == Some(id) && project.matches(labels(&current)) && !auto_removes(current.host_config.as_ref());
        is_retainable.ok_or_else(|| Conflict { name: address.clone(), owner: ConflictOwner::Container(current.id.clone()) })?;
        self.stop(id).await?;
        OptionFuture::from((name_of(&current) != Some(&address)).then(|| self.rename(id, &address))).await.unwrap_or(Ok(()))
    }
}

// --- [SETTLEMENT]

impl Docker {
    async fn settle_each(&self, project: &Project, settling: Vec<(Replacement, Request)>) -> Result<(), NEVec<DockerError>> {
        let Some(settling) = NEVec::try_from_vec(settling) else { return Ok(()) };
        let (docker, owner) = (self.clone(), project.clone());
        let effect = async move {
            let settled = future::join_all(settling.iter().map(|(replacement, request)| docker.settle_one(&owner, replacement, *request))).await;
            combine_failures(settled.into_iter().filter_map(Result::err).flatten().collect())
        };
        self.completing(project, effect).await
    }

    async fn settle_one(&self, project: &Project, replacement: &Replacement, request: Request) -> Result<(), NEVec<DockerError>> {
        let unready = match (replacement.phase, request) {
            (Phase::Installed(_), Request::Recover | Request::Plan(Handover::Keep | Handover::Complete | Handover::Archive)) => self.unready_successor(project, replacement).await?,
            (Phase::Installed(_), Request::Settle(_) | Request::Plan(Handover::RollBack)) | (Phase::Kept | Phase::Leaving(_), _) => None,
        };
        let asked = match (&unready, request) {
            (Some(_), _) => Some(Handover::RollBack),
            (None, Request::Recover) => None,
            (None, Request::Settle(handover) | Request::Plan(handover)) => Some(handover),
        };
        let settled = self.perform(project, replacement.commands(project, replacement.due(asked)?)).await;
        match (unready, request) {
            (None, _) => settled,
            (Some(failure), Request::Plan(_)) => Err(joined(failure.into(), settled)),
            (Some(failure), Request::Recover | Request::Settle(_)) => {
                tracing::warn!(name = replacement.name(), error = %Report::new(&failure), "rolled back an interrupted replacement that is no longer ready");
                settled
            }
        }
    }

    async fn settle_own(&self, project: &Project, transaction: &str, handover: Handover) -> Result<(), NEVec<DockerError>> {
        match self.read_replacements(project).await?.into_iter().find(|replacement| replacement.id == transaction) {
            None => Ok(()),
            Some(replacement) if replacement.phase == Phase::Leaving(Handover::RollBack) => {
                let replacement = self.without_overtaken(replacement).await?;
                self.unfenced().settle_one(project, &replacement, Request::Settle(handover)).await
            }
            Some(replacement) => self.settle_one(project, &replacement, Request::Settle(handover)).await,
        }
    }

    async fn without_overtaken(&self, replacement: Replacement) -> Result<Replacement, DockerError> {
        let naming = replacement.predecessors.into_iter().map(async |record| {
            let (former, holder) = future::join(self.container(&record.id), self.container(&record.name)).await;
            let is_overtaken = match (former?, holder?) {
                (Some(former), Some(holder)) => holder.id != former.id && !is_original(&holder, &former),
                (None, _) | (_, None) => false,
            };
            Ok::<_, DockerError>((!is_overtaken).then_some(record))
        });
        let predecessors = future::join_all(naming).await.into_iter().filter_map(Result::transpose).collect::<Result<_, _>>()?;
        Ok(Replacement { predecessors, ..replacement })
    }

    async fn unready_successor(&self, project: &Project, replacement: &Replacement) -> Result<Option<DockerError>, DockerError> {
        let checking = replacement.successors.iter().map(async |record| match self.container(&record.id).await? {
            Some(successor) if status(&successor) == Some(ContainerStateStatusEnum::CREATED) => Ok(()),
            Some(successor) => self.wait_ready_as_recorded(project, &successor).await,
            None => Err(DockerError::missing(&record.name)),
        });
        match future::join_all(checking).await.into_iter().collect::<Result<(), _>>() {
            Ok(()) => Ok(None),
            Err(failure @ (DockerError::NotReady { .. } | DockerError::Missing { .. })) => Ok(Some(failure)),
            Err(failure) => Err(failure),
        }
    }
}

fn is_original(container: &ContainerInspectResponse, copy: &ContainerInspectResponse) -> bool { auto_removes(copy.host_config.as_ref()) && labels(container) == labels(copy) }

fn joined(mut failures: NEVec<DockerError>, settled: Result<(), NEVec<DockerError>>) -> NEVec<DockerError> {
    failures.extend(settled.err().into_iter().flatten());
    failures
}

// --- [COMMANDS]

impl Docker {
    async fn perform(&self, project: &Project, commands: Vec<Command<'_>>) -> Result<(), NEVec<DockerError>> {
        let performing = stream::iter(commands).map(Ok::<_, NEVec<DockerError>>).try_fold(Vec::new(), async |unready, command| {
            match command {
                Command::Rename(names) => self.rename_each(&names).await?,
                Command::Reclaim(predecessors) => {
                    let reclaimed = future::join_all(predecessors.iter().map(|record| self.reclaim(record))).await;
                    combine_failures(reclaimed.into_iter().filter_map(Result::err).collect())?;
                }
                Command::Attach(Record { id, aliases, .. }) => {
                    let former = self.container(id).await?;
                    OptionFuture::from(former.as_ref().map(|former| self.attach_aliases(former, aliases))).await.unwrap_or(Ok(()))?;
                }
                Command::Drain(Record { id, .. }) => self.drain_and_stop(project, id).await?,
                Command::Retire(Record { id, .. }) => self.retire(id).await?,
                Command::Remove(Record { id, .. }) => self.stop_and_remove(id).await?,
                Command::Revive(predecessors) => {
                    let revived = stream::iter(predecessors).then(|record| Box::pin(self.revive(project, record))).try_collect::<Vec<_>>().await?;
                    return Ok(unready.into_iter().chain(revived.into_iter().flatten()).collect());
                }
            }
            Ok(unready)
        });
        combine_failures(performing.await?)
    }

    async fn rename_each(&self, names: &[(&str, String)]) -> Result<(), NEVec<DockerError>> {
        let renamed = future::join_all(names.iter().map(|(id, name)| self.rename(id, name))).await;
        combine_failures(renamed.into_iter().filter_map(Result::err).collect())
    }

    async fn reclaim(&self, Record { id, name, .. }: &Record) -> Result<(), DockerError> {
        let (former, holder) = future::join(self.container(id), self.container(name)).await;
        let former = former?.ok_or_else(|| DockerError::missing(name))?;
        match holder?.filter(|holder| holder.id != former.id) {
            None => Ok(()),
            Some(original) if is_original(&original, &former) => self.stop_and_remove(id_of(&original)?).await,
            Some(holder) => Err(Conflict { name: name.clone(), owner: ConflictOwner::Container(holder.id) }.into()),
        }
    }

    async fn revive(&self, project: &Project, Record { id, name, role, .. }: &Record) -> Result<Option<DockerError>, DockerError> {
        match role {
            Role::Serving | Role::Interrupted => {
                let former = self.container(id).await?.ok_or_else(|| DockerError::missing(name))?;
                match self.launch(id).await {
                    Err(lost) if lost.status().is_none() => Err(lost),
                    launched => match (launched, self.rename(id, name).await) {
                        (Err(refused), _) => Ok(Some(refused)),
                        (Ok(_), renamed) => {
                            renamed?;
                            Ok(self.wait_ready_as_recorded(project, &former).await.err())
                        }
                    },
                }
            }
            Role::Incoming | Role::Installed | Role::Withdrawn | Role::Copy | Role::Stopped => self.rename(id, name).await.map(|()| None),
        }
    }
}

// --- [ABANDONED]

fn abandoned() -> MutexGuard<'static, BTreeMap<(String, Namespace, String), TaskTracker>> {
    let mut abandoned = ABANDONED.lock();
    abandoned.retain(|_, tracker| !tracker.is_empty());
    abandoned
}

impl Docker {
    fn completing<T: Send + 'static>(
        &self,
        Project { namespace, name, .. }: &Project,
        effect: impl Future<Output = Result<T, NEVec<DockerError>>> + Send + 'static,
    ) -> impl Future<Output = Result<T, NEVec<DockerError>>> {
        let (caller, gone) = oneshot::channel();
        let finishing = self.finishing(Box::pin(effect.inspect(move |_| drop(gone))));
        let (namespace, name) = (namespace.clone(), name.clone());
        async move {
            let engine = self.first_daemon_id().await?.to_owned();
            let abandoning = DropGuard::new(caller, |caller| {
                let mut abandoned = abandoned();
                let tracker = abandoned.entry((engine, namespace, name)).or_default();
                _ = tracker.close();
                drop(caller.send(tracker.token()));
            });
            let done = finishing.await;
            drop(DropGuard::dismiss(abandoning));
            done
        }
    }

    pub(crate) async fn abandoned_finished(&self, Project { namespace, name, .. }: &Project) -> Result<(), DockerError> {
        if !abandoned().keys().any(|(_, space, project)| (space, project) == (namespace, name)) {
            return Ok(());
        }
        let engine = self.first_daemon_id().await?.to_owned();
        let tracker = abandoned().get(&(engine, namespace.clone(), name.clone())).cloned();
        _ = OptionFuture::from(tracker.as_ref().map(TaskTracker::wait)).await;
        Ok(())
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::occupancy::Occupancy;
pub use self::occupancy::{Succession, stops_first};
pub(crate) use self::records::{NamedContainer, Record, Role};
