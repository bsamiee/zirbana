use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{self, FutureExt, OptionFuture};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};

use self::records::aside_name;
use crate::client::Docker;
use crate::containers::specification::ContainerSpec;
use crate::containers::succession::Order;
use crate::containers::{Container, State, comparison::Difference};
use crate::errors::{DockerError, combine_failures};
use crate::ownership::{Conflict, ConflictOwner, Project};

// --- [MODULES] -------------------------------------------------------------------------

mod installation;
mod records;
mod storage;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub spec: ContainerSpec,
    pub predecessor: Option<String> = None,
    pub order: Option<Order> = None,
    pub reasons: Vec<Difference> = Vec::new(),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handover {
    Complete,
    RollBack,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Returning,
    Ready,
    Kept,
    Leaving,
}

impl Stage {
    pub(super) const fn due(self) -> Option<Handover> {
        match self {
            Self::Returning => Some(Handover::RollBack),
            Self::Ready | Self::Leaving => Some(Handover::Complete),
            Self::Kept => None,
        }
    }

    const fn admits(self, handover: Handover) -> bool {
        match (self, handover) {
            (Self::Returning, Handover::Complete) | (Self::Leaving, Handover::RollBack) => false,
            (Self::Ready | Self::Kept, _) | (Self::Returning, Handover::RollBack) | (Self::Leaving, Handover::Complete) => true,
        }
    }
}

#[derive(Debug)]
pub(super) struct Replacement {
    pub(super) id: String,
    pub(super) stage: Stage,
    pub(super) successors: Vec<Record>,
    pub(super) predecessors: Vec<Record>,
}

impl Replacement {
    pub(super) fn records(&self) -> impl Iterator<Item = &Record> { self.successors.iter().chain(&self.predecessors) }

    pub(super) fn name(&self) -> &str { self.records().next().map_or(&self.id, |record| &record.name) }

    pub(super) fn conflict(&self, owner: ConflictOwner) -> DockerError { Conflict { name: self.name().to_owned(), owner }.into() }

    pub(super) const fn sides(&self, handover: Handover) -> (&[Record], &[Record]) {
        match handover {
            Handover::Complete => (self.successors.as_slice(), self.predecessors.as_slice()),
            Handover::RollBack => (self.predecessors.as_slice(), self.successors.as_slice()),
        }
    }

    fn includes(&self, id: &str) -> bool {
        let current = match self.successors.as_slice() {
            [] => self.predecessors.as_slice(),
            successors => successors,
        };
        current.iter().any(|record| record.id == id)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REPLACEMENTS]

impl Docker {
    async fn replacements_of(&self, project: &Project) -> Result<Vec<Replacement>, DockerError> {
        self.abandoned().await;
        self.read_replacements(project).await
    }

    pub async fn replacements(&self, project: &Project) -> Result<BTreeSet<String>, DockerError> {
        Ok(self.replacements_of(project).await?.iter().filter(|replacement| replacement.stage != Stage::Kept).map(|replacement| replacement.name().to_owned()).collect())
    }

    pub async fn settle(&self, project: &Project, installed: &str, handover: Handover) -> Result<(), NEVec<DockerError>> {
        let settling = self.replacements_of(project).await?.into_iter().filter(|replacement| replacement.includes(installed));
        combine_failures(self.settle_each(project, settling.map(|replacement| (replacement, handover))).await?)
    }

    pub async fn withdraw(&self, project: &Project, installed: &str) -> Result<(), NEVec<DockerError>> {
        let replacements = self.replacements_of(project).await?.into_iter().filter(|replacement| replacement.includes(installed)).collect::<Vec<_>>();
        match (replacements.is_empty(), self.container(installed).await?) {
            (false, _) => combine_failures(self.settle_each(project, replacements.into_iter().map(|replacement| (replacement, Handover::RollBack))).await?),
            (true, None) => Ok(()),
            (true, Some(current)) if current.id == installed && project.matches(current.labels()) => Ok(self.stop_and_remove(installed).await?),
            (true, Some(foreign)) => Err(DockerError::from(Conflict { name: installed.to_owned(), owner: ConflictOwner::Container(Some(foreign.id)) }).into()),
        }
    }

    pub async fn recover_replacements(&self, project: &Project, is_selected: impl Fn(&str) -> bool) -> Result<(), NEVec<DockerError>> {
        self.finished().await;
        let selected = self.replacements_of(project).await?.into_iter().filter(|replacement| is_selected(replacement.name()));
        self.recover_each(project, selected).await
    }

    async fn recover_each(&self, project: &Project, replacements: impl IntoIterator<Item = Replacement>) -> Result<(), NEVec<DockerError>> {
        let unfinished = replacements.into_iter().filter_map(|replacement| replacement.stage.due().map(|due| (replacement, due)));
        for unready in self.settle_each(project, unfinished).await? {
            tracing::warn!(error = %Report::new(&unready), "went back from an interrupted replacement that is no longer ready");
        }
        Ok(())
    }

    pub(super) async fn settle_planned(&self, project: &Project, planned: &BTreeMap<String, Handover>) -> Result<(), NEVec<DockerError>> {
        let settling = self.replacements_of(project).await?.into_iter().filter_map(|replacement| planned.get(&replacement.id).map(|due| (replacement, *due)));
        combine_failures(self.settle_each(project, settling).await?)
    }
}

// --- [SETTLEMENT]

impl Docker {
    async fn settle_each(&self, project: &Project, settling: impl IntoIterator<Item = (Replacement, Handover)>) -> Result<Vec<DockerError>, NEVec<DockerError>> {
        let groups: (Vec<_>, Vec<_>) = settling.into_iter().partition(|(replacement, _)| replacement.predecessors.is_empty());
        let mut unready = Vec::new();
        for group in <[_; 2]>::from(groups) {
            let settling = group.into_iter().map(|(replacement, handover)| {
                let (docker, project) = (self.clone(), project.clone());
                self.finishing(Box::pin(async move { docker.settle_checked(&project, &replacement, handover).await }))
            });
            let (settled, failures): (Vec<_>, Vec<_>) = future::join_all(settling).await.into_iter().partition_result();
            combine_failures(failures.into_iter().flatten().collect())?;
            unready.extend(settled.into_iter().flatten());
        }
        Ok(unready)
    }

    async fn settle_checked(&self, project: &Project, replacement: &Replacement, handover: Handover) -> Result<Option<DockerError>, NEVec<DockerError>> {
        let unready = match (replacement.stage, handover) {
            (Stage::Ready, Handover::Complete) => self.unready_successor(project, replacement).await?,
            (Stage::Returning | Stage::Kept | Stage::Leaving, _) | (Stage::Ready, Handover::RollBack) => None,
        };
        let settled = self.settle_one(project, replacement, unready.as_ref().map_or(handover, |_| Handover::RollBack)).await;
        match (unready, settled) {
            (unready, Ok(())) => Ok(unready),
            (None, Err(failures)) => Err(failures),
            (Some(unready), failed) => Err(joined(unready.into(), failed)),
        }
    }

    async fn settle_own(&self, project: &Project, transaction: &str, handover: Handover) -> Result<(), NEVec<DockerError>> {
        match self.read_replacements(project).await?.into_iter().find(|replacement| replacement.id == transaction) {
            None => Ok(()),
            Some(replacement) if replacement.stage == Stage::Returning => {
                let replacement = self.without_overtaken(replacement).await?;
                self.unfenced().settle_one(project, &replacement, handover).await
            }
            Some(replacement) => self.settle_one(project, &replacement, handover).await,
        }
    }

    async fn settle_one(&self, project: &Project, replacement: &Replacement, handover: Handover) -> Result<(), NEVec<DockerError>> {
        replacement.stage.admits(handover).ok_or_else(|| replacement.conflict(ConflictOwner::Replacement))?;
        match handover {
            Handover::Complete => self.complete(project, replacement).boxed().await,
            Handover::RollBack => self.roll_back(project, replacement).boxed().await,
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
            Some(Container { state: State::Created, .. }) => Ok(()),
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

fn is_original(container: &Container, copy: &Container) -> bool { copy.removes_itself() && container.labels() == copy.labels() }

pub(super) fn raised<E: From<DockerError>>(failures: NEVec<DockerError>) -> NEVec<E> { failures.into_nonempty_iter().map(E::from).collect() }

fn joined(mut failures: NEVec<DockerError>, settled: Result<(), NEVec<DockerError>>) -> NEVec<DockerError> {
    failures.extend(settled.err().into_iter().flatten());
    failures
}

// --- [COMPLETION]

impl Docker {
    async fn complete(&self, project: &Project, Replacement { predecessors, .. }: &Replacement) -> Result<(), NEVec<DockerError>> {
        for Record { id, .. } in predecessors.iter().rev() {
            self.retire(project, id).await?;
        }
        Ok(())
    }
}

// --- [ROLLBACK]

impl Docker {
    async fn roll_back(&self, project: &Project, Replacement { id: transaction, successors, predecessors, .. }: &Replacement) -> Result<(), NEVec<DockerError>> {
        let installed = successors.iter().filter(|record| record.role == Role::Installed);
        self.rename_each(installed.map(|Record { id, position, name, .. }| (id, aside_name(project, transaction, Role::Incoming, *position, name)))).await?;
        let reclaimed = future::join_all(predecessors.iter().map(|record| self.reclaim(record).boxed())).await;
        combine_failures(reclaimed.into_iter().filter_map(Result::err).collect())?;
        for Record { id, aliases, .. } in predecessors {
            let former = self.rejoined(&project.namespace, id).await?;
            OptionFuture::from(former.as_ref().map(|former| self.attach_aliases(&project.namespace, former, aliases))).await.unwrap_or(Ok(()))?;
        }
        let unready = match predecessors.iter().find_map(|record| record.role.order()) {
            Some(Order::StopFirst) => {
                self.dismiss_each(project, successors).await?;
                self.revive_each(project, predecessors).await?
            }
            Some(Order::StartFirst) | None => {
                let unready = self.revive_each(project, predecessors).await?;
                self.dismiss_each(project, successors).await?;
                unready
            }
        };
        combine_failures(unready)
    }

    async fn dismiss_each(&self, project: &Project, successors: &[Record]) -> Result<(), DockerError> {
        for Record { id, role, .. } in successors.iter().rev() {
            OptionFuture::from((*role == Role::Installed).then(|| self.drain_and_stop(project, id, Duration::MAX).boxed())).await.unwrap_or(Ok(()))?;
            self.stop_and_remove(id).await?;
        }
        Ok(())
    }

    async fn revive_each(&self, project: &Project, predecessors: &[Record]) -> Result<Vec<DockerError>, DockerError> {
        let mut unready = Vec::new();
        for record in predecessors {
            unready.extend(Box::pin(self.revive(project, record)).await?);
        }
        Ok(unready)
    }

    async fn rename_each(&self, names: impl IntoIterator<Item = (&String, String)>) -> Result<(), NEVec<DockerError>> {
        let renamed = future::join_all(names.into_iter().map(async |(id, name)| self.rename(id, &name).await)).await;
        combine_failures(renamed.into_iter().filter_map(Result::err).collect())
    }

    async fn reclaim(&self, Record { id, name, .. }: &Record) -> Result<(), DockerError> {
        let (former, holder) = future::join(self.container(id), self.container(name)).await;
        let former = former?.ok_or_else(|| DockerError::missing(name))?;
        match holder?.filter(|holder| holder.id != former.id) {
            None => Ok(()),
            Some(original) if is_original(&original, &former) => self.stop_and_remove(&original.id).await,
            Some(holder) => Err(Conflict { name: name.clone(), owner: ConflictOwner::Container(Some(holder.id)) }.into()),
        }
    }

    async fn revive(&self, project: &Project, Record { id, name, role, .. }: &Record) -> Result<Option<DockerError>, DockerError> {
        let Some(_) = role.order() else { return self.rename(id, name).await.map(|()| None) };
        let former = self.container(id).await?.ok_or_else(|| DockerError::missing(name))?;
        match self.launch_or_renew(project, &former, name).await {
            Err(lost) if lost.status().is_none() => Err(lost),
            Err(refused) => {
                drop(self.rename(id, name).await);
                Ok(Some(refused))
            }
            Ok(started) => {
                OptionFuture::from((started.name != *name).then(|| self.rename(&started.id, name))).await.unwrap_or(Ok(()))?;
                Ok(self.wait_ready_as_recorded(project, &Container { name: name.clone(), ..started }).await.err())
            }
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(super) use self::records::{NamedContainer, Record, Role};
