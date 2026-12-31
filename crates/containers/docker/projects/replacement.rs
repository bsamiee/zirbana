use core::time::Duration;
use std::collections::BTreeSet;
use std::error::Report;

use futures::future::{self, BoxFuture, FutureExt, OptionFuture};

use self::records::{Receipt, Role, aside_name};
use crate::client::ProjectClient;
use crate::containers::specification::ContainerSpec;
use crate::containers::succession::Order;
use crate::containers::{Container, State, comparison::Difference};
use crate::errors::DockerError;
use crate::ownership::{Conflict, ConflictReason, Resource};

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
    Ready,
    Kept,
    Begun(Handover),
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

    pub(super) fn conflict(&self, reason: ConflictReason) -> DockerError { Conflict { resource: Resource::Container(self.name().to_owned()), reason }.into() }

    pub(super) const fn sides(&self, handover: Handover) -> (&[Record], &[Record]) {
        match handover {
            Handover::Complete => (self.successors.as_slice(), self.predecessors.as_slice()),
            Handover::RollBack => (self.predecessors.as_slice(), self.successors.as_slice()),
        }
    }

    fn includes(&self, id: &str) -> bool {
        let current = if self.successors.is_empty() { &self.predecessors } else { &self.successors };
        current.iter().any(|record| record.id == id)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REPLACEMENTS]

impl ProjectClient {
    pub async fn replacements(&self) -> Result<BTreeSet<String>, DockerError> {
        self.abandoned().await;
        Ok(self.read_replacements().await?.iter().filter(|replacement| replacement.stage != Stage::Kept).map(|replacement| replacement.name().to_owned()).collect())
    }

    pub async fn settle(&self, installed: &str, handover: Handover) -> Result<(), DockerError> { self.settle_each(|replacement| replacement.includes(installed), |_| Some(handover)).await.map(drop) }

    pub async fn withdraw(&self, installed: &str) -> Result<(), DockerError> {
        if self.settle_each(|replacement| replacement.includes(installed), |_| Some(Handover::RollBack)).await? {
            return Ok(());
        }
        match self.container(installed).await? {
            None => Ok(()),
            Some(current) if current.id == installed && self.project.matches(current.labels()) => self.stop_and_remove(installed).await,
            Some(foreign) => Err(outside(installed, foreign)),
        }
    }

    pub async fn recover(&self, is_selected: impl Fn(&str) -> bool) -> Result<(), DockerError> {
        self.finished().await;
        self.recover_each(|replacement| is_selected(replacement.name())).await
    }

    pub(super) async fn recover_each(&self, is_selected: impl Fn(&Replacement) -> bool) -> Result<(), DockerError> {
        self.settle_each(|replacement| replacement.stage != Stage::Kept && is_selected(replacement), |_| None).await.map(drop)
    }
}

// --- [SETTLEMENT]

impl ProjectClient {
    pub(super) async fn settle_each(&self, is_selected: impl Fn(&Replacement) -> bool, asked: impl Fn(&Replacement) -> Option<Handover>) -> Result<bool, DockerError> {
        self.abandoned().await;
        let selected = self.read_replacements().await?.into_iter().filter(is_selected);
        let groups: (Vec<_>, Vec<_>) = selected.partition(|replacement| replacement.predecessors.is_empty());
        let is_any = !(groups.0.is_empty() && groups.1.is_empty());
        for group in <[_; 2]>::from(groups) {
            let settling = group.into_iter().map(|replacement| {
                let (client, asked) = (self.clone(), asked(&replacement));
                self.finishing(Box::pin(async move { client.go_on(&replacement, asked).await }))
            });
            DockerError::gather(future::join_all(settling).await)?;
        }
        Ok(is_any)
    }

    fn settle_own<'own>(&'own self, transaction: &'own str, handover: Handover) -> BoxFuture<'own, Result<(), DockerError>> {
        let settling = async move {
            let Some(own) = self.read_replacements().await?.into_iter().find(|replacement| replacement.id == transaction) else { return Ok(()) };
            let (client, stage, asked) = match own.stage {
                Stage::Ready | Stage::Kept => (self.clone(), Stage::Begun(handover), None),
                Stage::Begun(Handover::Complete) => (self.clone(), own.stage, None),
                Stage::Begun(Handover::RollBack) => (self.unfenced(), own.stage, Some(handover)),
            };
            client.go_on(&Replacement { stage, ..own }, asked).await
        };
        settling.boxed()
    }

    async fn go_on(&self, replacement: &Replacement, asked: Option<Handover>) -> Result<(), DockerError> {
        let (handover, unready) = match (replacement.stage, asked) {
            (Stage::Begun(begun), Some(asked)) if begun != asked => return Err(replacement.conflict(ConflictReason::Replacement)),
            (Stage::Kept, None) => return Err(replacement.conflict(ConflictReason::Replacement)),
            (Stage::Ready, None | Some(Handover::Complete)) => match self.unready_successor(replacement).await? {
                None => (Handover::Complete, None),
                unready => (Handover::RollBack, unready),
            },
            (Stage::Begun(handover), _) | (Stage::Ready | Stage::Kept, Some(handover)) => (handover, None),
        };
        let settled = match handover {
            Handover::Complete => self.complete(replacement).boxed().await,
            Handover::RollBack => self.roll_back(replacement).boxed().await,
        };
        match (settled, unready, asked) {
            (Ok(()), Some(unready), None) => {
                tracing::warn!(error = %Report::new(&unready), "went back from an interrupted replacement that is no longer ready");
                Ok(())
            }
            (settled, unready, _) => DockerError::all(unready.into_iter().chain(settled.err())),
        }
    }

    async fn unready_successor(&self, replacement: &Replacement) -> Result<Option<DockerError>, DockerError> {
        let checking = replacement.successors.iter().map(async |record| match self.container(&record.id).await? {
            Some(Container { state: State::Created, .. }) => Ok(()),
            Some(successor) => self.wait_ready_as_recorded(&successor).await,
            None => Err(DockerError::missing(&record.name)),
        });
        match future::join_all(checking).await.into_iter().collect::<Result<(), _>>() {
            Ok(()) => Ok(None),
            Err(failure @ (DockerError::NotReady { .. } | DockerError::Missing { .. })) => Ok(Some(failure)),
            Err(failure) => Err(failure),
        }
    }
}

pub(super) fn outside(name: &str, holder: Container) -> DockerError { Conflict { resource: Resource::Container(name.to_owned()), reason: ConflictReason::Outside(Some(holder.id)) }.into() }

// --- [COMPLETION]

impl ProjectClient {
    async fn complete(&self, Replacement { predecessors, .. }: &Replacement) -> Result<(), DockerError> {
        for Record { id, .. } in predecessors.iter().rev() {
            self.retire(id).await?;
        }
        Ok(())
    }
}

// --- [ROLLBACK]

impl ProjectClient {
    async fn roll_back(&self, Replacement { id: transaction, successors, predecessors, .. }: &Replacement) -> Result<(), DockerError> {
        let installed = successors.iter().filter(|record| record.role == Role::Installed);
        self.rename_each(installed.map(|Record { id, position, name, .. }| (id, aside_name(&self.project, transaction, Role::Incoming, *position, name)))).await?;
        DockerError::gather(future::join_all(predecessors.iter().map(|record| self.remove_original(record).boxed())).await)?;
        for Record { id, .. } in predecessors {
            let former = self.rejoined(id).await?;
            OptionFuture::from(former.as_ref().map(|former| self.return_aliases(former))).await.unwrap_or(Ok(()))?;
        }
        let stopped_first = predecessors.iter().any(|record| record.role == Role::Former(Some(Order::StopFirst)));
        if stopped_first {
            self.dismiss_each(successors).await?;
        }
        let mut failures = Vec::new();
        for record in predecessors {
            failures.extend(Box::pin(self.revive(record)).await?);
        }
        if !stopped_first {
            self.dismiss_each(successors).await?;
        }
        DockerError::all(failures)
    }

    async fn dismiss_each(&self, successors: &[Record]) -> Result<(), DockerError> {
        for Record { id, role, .. } in successors.iter().rev() {
            OptionFuture::from((*role == Role::Installed).then(|| self.drain_and_stop(id, Duration::MAX).boxed())).await.unwrap_or(Ok(()))?;
            self.stop_and_remove(id).await?;
        }
        Ok(())
    }

    async fn rename_each(&self, names: impl IntoIterator<Item = (&String, String)>) -> Result<(), DockerError> {
        DockerError::gather(future::join_all(names.into_iter().map(async |(id, name)| self.rename(id, &name).await)).await).map(drop)
    }

    async fn remove_original(&self, Record { id, name, .. }: &Record) -> Result<(), DockerError> {
        let (copy, holder) = future::join(self.container(id), self.container(name)).await;
        match (copy?, holder?) {
            (Some(copy), Some(original)) if Receipt::read(&self.project, copy.labels()).is_some_and(|receipt| receipt.renews.contains(&original.id)) => self.stop_and_remove(&original.id).await,
            _ => Ok(()),
        }
    }

    async fn revive(&self, Record { id, name, role, .. }: &Record) -> Result<Option<DockerError>, DockerError> {
        let Role::Former(Some(_)) = role else { return self.take_name(id, name).await };
        let former = self.container(id).await?.ok_or_else(|| DockerError::missing(name))?;
        let started = match self.launch_or_renew(&former, name).await {
            Err(lost) if lost.status().is_none() => return Err(lost),
            Err(refused) => {
                drop(self.rename(id, name).await);
                return Ok(Some(refused));
            }
            Ok(started) => started,
        };
        let taken = if started.name == *name { None } else { self.take_name(&started.id, name).await? };
        Ok(match taken {
            None => self.wait_ready_as_recorded(&Container { name: name.clone(), ..started }).await.err(),
            taken => taken,
        })
    }

    async fn take_name(&self, id: &str, name: &str) -> Result<Option<DockerError>, DockerError> {
        match self.rename(id, name).await {
            Err(taken) if taken.status() == Some(409) => Ok(Some(self.container(name).await?.map_or(taken, |holder| outside(name, holder)))),
            renamed => renamed.map(|()| None),
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(super) use self::records::Record;
