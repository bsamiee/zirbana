use core::iter;
use std::collections::{BTreeSet, HashMap};
use std::error::Report;

use bollard::models::ContainerSummary;
use futures::future::{self, BoxFuture, FutureExt};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::client::ProjectClient;
use crate::containers::specification::ContainerSpec;
use crate::containers::succession::Order;
use crate::containers::{Container, State, comparison::Difference, names};
use crate::errors::{DockerError, decode};
use crate::ownership::{Conflict, ConflictReason, Label, Project, Resource};
use crate::projects::Observation;

// --- [MODULES] -------------------------------------------------------------------------

mod installation;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display, strum::EnumString)]
#[strum(serialize_all = "kebab-case")]
enum Role {
    Installed,
    Incoming,
    Stopped,
    StartFirst,
    StopFirst,
}

impl Role {
    const fn is_former(self) -> bool { matches!(self, Self::Stopped | Self::StartFirst | Self::StopFirst) }
}

#[derive(Debug, Serialize, Deserialize)]
struct Receipt {
    transaction: Uuid,
    position: usize,
    keeps_predecessor: bool,
    predecessor: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    renews: Vec<String>,
}

impl Receipt {
    fn read(project: &Project, labels: &HashMap<String, String>) -> Option<Self> { decode("replacement of a container", project.namespace.value(Some(labels), Label::Replacement)?.as_bytes()).ok() }
}

#[derive(Debug)]
pub(super) struct Record {
    transaction: Uuid,
    pub(super) id: String,
    pub(super) name: String,
    role: Role,
    position: usize,
    receipt: Option<Receipt>,
    is_own: bool,
}

impl Record {
    fn read(project: &Project, held: &ContainerSummary, name: &str) -> Option<Self> {
        let labels = held.labels.as_ref().filter(|labels| project.manages(Some(labels)))?;
        let receipt = Receipt::read(project, labels);
        let (transaction, role, position, name) = match name.strip_prefix(&aside_prefix(project)) {
            Some(aside) => {
                let [transaction, role, position, name] = aside.splitn(4, '.').collect_array()?;
                (transaction.parse().ok()?, role.parse().ok()?, position.parse().ok()?, name)
            }
            None => receipt.as_ref().map(|receipt| (receipt.transaction, Role::Installed, receipt.position, name))?,
        };
        Some(Self { transaction, id: held.id.clone()?, name: name.to_owned(), role, position, receipt, is_own: project.matches(Some(labels)) })
    }

    fn among<'held>(project: &'held Project, listed: impl IntoIterator<Item = &'held ContainerSummary>) -> impl Iterator<Item = Self> {
        listed.into_iter().flat_map(move |held| names(held).filter_map(move |name| Self::read(project, held, name)))
    }

    fn renews(&self) -> impl Iterator<Item = &String> { self.receipt.iter().flat_map(|receipt| &receipt.renews) }
}

#[derive(Debug)]
pub(super) struct Replacement {
    pub(super) id: Uuid,
    pub(super) stage: Stage,
    pub(super) successors: Vec<Record>,
    pub(super) predecessors: Vec<Record>,
}

impl Replacement {
    pub(super) fn read<'held>(project: &'held Project, listed: impl IntoIterator<Item = &'held ContainerSummary>) -> Vec<Self> {
        let records = Record::among(project, listed).collect::<Vec<_>>();
        let installed = records.iter().filter(|record| record.role == Role::Installed).filter_map(|record| record.receipt.as_ref());
        let claims = installed.flat_map(|receipt| receipt.predecessor.iter().chain(&receipt.renews).map(|former| (former.clone(), (receipt.transaction, receipt.position))));
        let claims = claims.collect::<HashMap<_, _>>();
        let placed = records.into_iter().map(|record| {
            let claim = iter::once(&record.id).chain(record.renews()).find_map(|id| claims.get(id)).filter(|_| record.role.is_former());
            let (transaction, position) = claim.copied().unwrap_or((record.transaction, record.position));
            Record { transaction, position, ..record }
        });
        let grouped = placed.into_group_map_by(|record| record.transaction).into_iter().sorted_by_key(|(id, _)| *id);
        grouped.filter_map(|(id, records)| Self::new(id, records)).collect()
    }

    fn new(id: Uuid, mut records: Vec<Record>) -> Option<Self> {
        records.iter().any(|record| record.role != Role::Installed).then_some(())?;
        records.sort_by_key(|record| record.position);
        let (predecessors, successors): (Vec<_>, Vec<_>) = records.into_iter().partition(|record| record.role.is_former());
        let has_left = |receipt: &Receipt| receipt.predecessor.is_some() && predecessors.iter().all(|record| record.position != receipt.position);
        let installed = successors.iter().map(|record| record.receipt.as_ref().filter(|_| record.role == Role::Installed)).collect::<Option<Vec<_>>>();
        let stage = match installed.as_deref() {
            None | Some([]) => Stage::Begun(Handover::RollBack),
            Some(receipts) if receipts.iter().any(|receipt| has_left(receipt) || !receipt.renews.is_empty()) => Stage::Begun(Handover::Complete),
            Some(receipts) if receipts.iter().any(|receipt| receipt.keeps_predecessor) => Stage::Kept,
            Some(_) => Stage::Ready,
        };
        Some(Self { id, stage, successors, predecessors })
    }

    pub(super) fn concerns(&self, spec: &ContainerSpec) -> bool { self.records().any(|record| spec.names().any(|name| *name == record.name)) }

    pub(super) fn records(&self) -> impl Iterator<Item = &Record> { self.successors.iter().chain(&self.predecessors) }
    pub(super) fn name(&self) -> &str { self.records().next().map_or_default(|record| record.name.as_str()) }

    pub(super) const fn sides(&self, handover: Handover) -> (&[Record], &[Record]) {
        match handover {
            Handover::Complete => (self.successors.as_slice(), self.predecessors.as_slice()),
            Handover::RollBack => (self.predecessors.as_slice(), self.successors.as_slice()),
        }
    }

    pub(super) fn conflict(&self, reason: ConflictReason) -> DockerError { Conflict { resource: Resource::Container(self.name().to_owned()), reason }.into() }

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

// --- [NAMES]

impl Project {
    pub fn runs_currently(&self, container: &ContainerSummary) -> bool { names(container).any(|name| self.is_current(container.labels.as_ref(), name)) }
    pub(crate) fn is_current(&self, labels: Option<&HashMap<String, String>>, name: &str) -> bool { self.owns(labels) && !is_aside(self, name) }
    pub(crate) fn declared_name<'name>(&self, name: &'name str) -> &'name str { name.strip_prefix(&aside_prefix(self)).and_then(|aside| aside.splitn(4, '.').nth(3)).unwrap_or(name) }
}

fn is_aside(project: &Project, name: &str) -> bool { name.starts_with(&aside_prefix(project)) }

fn aside_name(project: &Project, transaction: Uuid, role: Role, position: usize, name: &str) -> String { format!("{}{}.{role}.{position}.{name}", aside_prefix(project), transaction.simple()) }

fn aside_prefix(project: &Project) -> String { format!("{}.", project.namespace.key(Label::Replacement)) }

// --- [READING]

impl ProjectClient {
    pub async fn current(&self, id: &str) -> Result<Option<Container>, DockerError> {
        if let Some(held) = self.container(id).await? {
            return Ok(Some(held));
        }
        let listed = self.summaries().await?;
        let is_copy = |record: &Record| record.is_own && record.role != Role::Incoming && record.renews().any(|former| former == id);
        match Record::among(&self.project, &listed).find(is_copy) {
            Some(copy) => self.container(&copy.id).await,
            None => Ok(None),
        }
    }

    async fn read_replacements(&self) -> Result<Vec<Replacement>, DockerError> {
        let mut replacements = Replacement::read(&self.project, &self.summaries().await?);
        replacements.retain(|replacement| replacement.records().any(|record| record.is_own));
        Ok(replacements)
    }
}

impl Observation {
    pub fn replacing(&self) -> BTreeSet<String> {
        let replacements = Replacement::read(&self.project, &self.listed);
        let replacing = replacements.iter().flat_map(Replacement::records).map(|record| record.id.as_str()).collect::<BTreeSet<_>>();
        self.containers.iter().filter(|container| replacing.contains(container.id.as_str())).map(|container| container.name.clone()).collect()
    }
}

// --- [SETTLEMENT]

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
        let is_unproven = (replacement.stage, handover) == (Stage::Ready, Handover::Complete);
        let Some(unready) = self.unready_among(if is_unproven { &replacement.successors } else { &[] }).await? else { return self.hand_over(replacement, handover).await };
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
            Handover::Complete => async move {
                for former in replacement.predecessors.iter().rev() {
                    self.retire(&former.id).await?;
                }
                Ok(())
            }
            .boxed(),
        }
    }

    async fn unready_among(&self, successors: &[Record]) -> Result<Option<DockerError>, DockerError> {
        let checking = successors.iter().map(async |record| match self.container(&record.id).await? {
            Some(Container { state: State::Created, .. }) => Ok(()),
            Some(successor) => self.wait_ready(&successor).await,
            None => Err(DockerError::missing(&record.name)),
        });
        match future::join_all(checking).await.into_iter().collect::<Result<(), _>>() {
            Ok(()) => Ok(None),
            Err(failure @ (DockerError::NotReady { .. } | DockerError::Missing { .. })) => Ok(Some(failure)),
            Err(failure) => Err(failure),
        }
    }
}

// --- [ROLLBACK]

impl ProjectClient {
    async fn roll_back(&self, Replacement { id: transaction, successors, predecessors, .. }: &Replacement) -> Result<(), DockerError> {
        let installed = successors.iter().filter(|record| record.role == Role::Installed);
        self.rename_each(installed.map(|Record { id, position, name, .. }| (id, aside_name(&self.project, *transaction, Role::Incoming, *position, name)))).await?;
        let removing = predecessors.iter().map(async |copy| match self.container(&copy.name).await? {
            Some(original) if copy.renews().any(|former| *former == original.id) => self.stop_and_remove(&original.id).boxed().await,
            Some(_) | None => Ok(()),
        });
        DockerError::gather(future::join_all(removing).await)?;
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
            match role {
                Role::Installed => self.drain_and_remove(id).boxed().await,
                Role::Incoming | Role::Stopped | Role::StartFirst | Role::StopFirst => self.stop_and_remove(id).await,
            }?;
        }
        Ok(())
    }

    async fn rename_each(&self, names: impl IntoIterator<Item = (&String, String)>) -> Result<(), DockerError> {
        DockerError::gather(future::join_all(names.into_iter().map(async |(id, name)| self.rename(id, &name).await)).await).map(drop)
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
                let unready = self.wait_ready(&started).await.err();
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

pub(super) fn outside(name: &str, holder: Container) -> DockerError { Conflict { resource: Resource::Container(name.to_owned()), reason: ConflictReason::Outside(Some(holder.id)) }.into() }
