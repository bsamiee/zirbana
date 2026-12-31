use core::time::Duration;
use std::collections::BTreeSet;
use std::error::Report;

use futures::future::{self, BoxFuture, FutureExt, OptionFuture};
use uuid::Uuid;

use self::records::{Role, aside_name};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Handover {
    #[display("complete the replacement")]
    Complete,
    #[display("roll back the replacement")]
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
    pub(super) id: Uuid,
    pub(super) stage: Stage,
    pub(super) successors: Vec<Record>,
    pub(super) predecessors: Vec<Record>,
}

impl Replacement {
    pub(super) fn records(&self) -> impl Iterator<Item = &Record> { self.successors.iter().chain(&self.predecessors) }

    pub(super) fn name(&self) -> &str { self.records().next().map_or_default(|record| record.name.as_str()) }

    pub(super) fn conflict(&self, reason: ConflictReason) -> DockerError { Conflict { resource: Resource::Container(self.name().to_owned()), reason }.into() }

    pub(super) const fn sides(&self, handover: Handover) -> (&[Record], &[Record]) {
        match handover {
            Handover::Complete => (self.successors.as_slice(), self.predecessors.as_slice()),
            Handover::RollBack => (self.predecessors.as_slice(), self.successors.as_slice()),
        }
    }

    fn includes(&self, container: &str) -> bool {
        let current = if self.successors.is_empty() { &self.predecessors } else { &self.successors };
        current.iter().any(|record| record.id == container || record.name == container)
    }

    fn handover(&self, asked: Option<Handover>) -> Result<Handover, DockerError> {
        match (self.stage, asked) {
            (Stage::Begun(begun), asked) if asked.is_none_or(|asked| asked == begun) => Ok(begun),
            (Stage::Ready, None) => Ok(Handover::Complete),
            (Stage::Ready | Stage::Kept, Some(asked)) => Ok(asked),
            (Stage::Begun(_), _) | (Stage::Kept, None) => Err(self.conflict(ConflictReason::Replacement)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REPLACEMENTS]

impl ProjectClient {
    pub async fn replacements(&self) -> Result<BTreeSet<String>, DockerError> {
        self.abandoned().await;
        Ok(self.read_replacements().await?.iter().filter(|replacement| replacement.stage != Stage::Kept).map(|replacement| replacement.name().to_owned()).collect())
    }

    pub async fn settle(&self, installed: &str, handover: Handover) -> Result<(), DockerError> { self.settle_each(|replacement| replacement.includes(installed), Some(handover)).await.map(drop) }

    pub async fn withdraw(&self, installed: &str) -> Result<(), DockerError> {
        let is_returned = self.settle_each(|replacement| replacement.includes(installed), Some(Handover::RollBack)).await?;
        if is_returned { Ok(()) } else { self.remove_held(installed, |labels| self.project.matches(labels)).await }
    }

    pub async fn recover(&self, is_selected: impl Fn(&str) -> bool) -> Result<(), DockerError> {
        self.finished().await;
        self.settle_each(|replacement| replacement.stage != Stage::Kept && is_selected(replacement.name()), None).await.map(drop)
    }
}

// --- [SETTLEMENT]

impl ProjectClient {
    pub(super) async fn settle_each(&self, is_selected: impl Fn(&Replacement) -> bool, asked: Option<Handover>) -> Result<bool, DockerError> {
        self.abandoned().await;
        let selected = self.read_replacements().await?.into_iter().filter(is_selected);
        let (arrivals, others): (Vec<_>, Vec<_>) = selected.partition(|replacement| replacement.predecessors.is_empty());
        let is_any = !(arrivals.is_empty() && others.is_empty());
        for group in [arrivals, others] {
            let settling = group.into_iter().map(|replacement| {
                let client = self.clone();
                self.finishing(Box::pin(async move { client.go_on(&replacement, asked).await }))
            });
            DockerError::gather(future::join_all(settling).await)?;
        }
        Ok(is_any)
    }

    async fn go_on(&self, replacement: &Replacement, asked: Option<Handover>) -> Result<(), DockerError> {
        let handover = replacement.handover(asked)?;
        let unproven = match (replacement.stage, handover) {
            (Stage::Ready, Handover::Complete) => replacement.successors.as_slice(),
            (Stage::Ready, Handover::RollBack) | (Stage::Kept | Stage::Begun(_), _) => &[],
        };
        let Some(unready) = self.unready_among(unproven).await? else { return self.hand_over(replacement, handover).await };
        let undone = self.hand_over(replacement, Handover::RollBack).await;
        match asked {
            Some(_) => Err(unready.beside(undone.err())),
            None => {
                tracing::warn!(error = %Report::new(&unready), "went back from an interrupted replacement that is no longer ready");
                undone
            }
        }
    }

    async fn conclude<T>(&self, transaction: Uuid, done: Result<T, DockerError>) -> Result<T, DockerError> {
        let (client, asked) = if done.is_ok() { (self.clone(), Handover::Complete) } else { (self.unfenced(), Handover::RollBack) };
        let settling = async {
            match client.read_replacements().await?.into_iter().find(|replacement| replacement.id == transaction) {
                None => Ok(()),
                Some(own) if own.stage == Stage::Begun(Handover::Complete) => client.hand_over(&own, Handover::Complete).await,
                Some(own) => client.hand_over(&own, own.handover(Some(asked))?).await,
            }
        };
        match (done, settling.await) {
            (Ok(done), settled) => settled.map(|()| done),
            (Err(failure), settled) => Err(failure.beside(settled.err())),
        }
    }

    fn hand_over<'run>(&'run self, replacement: &'run Replacement, handover: Handover) -> BoxFuture<'run, Result<(), DockerError>> {
        match handover {
            Handover::RollBack => self.roll_back(replacement).boxed(),
            Handover::Complete => {
                let retiring = async move {
                    for former in replacement.predecessors.iter().rev() {
                        self.retire(&former.id).await?;
                    }
                    Ok(())
                };
                retiring.boxed()
            }
        }
    }

    async fn unready_among(&self, successors: &[Record]) -> Result<Option<DockerError>, DockerError> {
        let checking = successors.iter().map(async |record| match self.container(&record.id).await? {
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

// --- [ROLLBACK]

impl ProjectClient {
    async fn roll_back(&self, Replacement { id: transaction, successors, predecessors, .. }: &Replacement) -> Result<(), DockerError> {
        let installed = successors.iter().filter(|record| record.role == Role::Installed);
        self.rename_each(installed.map(|Record { id, position, name, .. }| (id, aside_name(&self.project, *transaction, Role::Incoming, *position, name)))).await?;
        DockerError::gather(future::join_all(predecessors.iter().map(|record| self.remove_original(record).boxed())).await)?;
        let stopped_first = predecessors.iter().any(|record| record.role == Role::StopFirst);
        let (before, after) = successors.split_at(if stopped_first { successors.len() } else { 0 });
        self.dismiss_each(before).await?;
        let mut failures = Vec::new();
        for record in predecessors {
            failures.extend(Box::pin(self.revive(record)).await?);
        }
        self.dismiss_each(after).await?;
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

    async fn remove_original(&self, copy: &Record) -> Result<(), DockerError> {
        match self.container(&copy.name).await? {
            Some(original) if copy.renews().any(|former| *former == original.id) => self.stop_and_remove(&original.id).await,
            Some(_) | None => Ok(()),
        }
    }

    async fn revive(&self, Record { id, name, role, .. }: &Record) -> Result<Option<DockerError>, DockerError> {
        if *role == Role::Stopped {
            return self.take_name(id, name).await;
        }
        let former = self.rejoined(id).await?;
        self.return_aliases(&former).await?;
        let (started, copied, unready) = match self.start_or_copy(&former, name).await {
            Err(lost) if lost.status().is_none() => return Err(lost),
            Err(refused) => (former.id, None, Some(refused)),
            Ok((started, copied)) => {
                let started = Container { name: name.clone(), ..started };
                let unready = self.wait_ready_as_recorded(&started).await.err();
                (started.id, copied, unready)
            }
        };
        let named = self.take_name(&started, name).await?.map_or(Ok(()), Err);
        let placed = match copied {
            Some(transaction) => self.conclude(transaction, named).await,
            None => named,
        };
        Ok(DockerError::all(unready.into_iter().chain(placed.err())).err())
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
