use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, ContainerSummary, EndpointSettings};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_registry::sha256;

use crate::client::Docker;
use crate::containers::{labels, name_of, names};
use crate::errors::{Conflict, ConflictOwner, DockerError, decode};
use crate::projects::replacement::{Handover, Retention};
use crate::projects::{Label, Observation, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) struct NamedContainer<'held> {
    pub name: &'held str,
    pub id: Option<&'held str>,
    pub labels: Option<&'held HashMap<String, String>>,
}

impl<'held> NamedContainer<'held> {
    pub(crate) fn listed(held: &'held ContainerSummary) -> impl Iterator<Item = Self> { names(held).map(|name| Self { name, id: held.id.as_deref(), labels: held.labels.as_ref() }) }

    pub(crate) fn inspected(held: &'held ContainerInspectResponse) -> Option<Self> { Some(Self { name: name_of(held)?, id: held.id.as_deref(), labels: labels(held) }) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
pub(super) enum Stage {
    Incoming,
    Running,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Preparing,
    Installed,
    Kept,
    Leaving(Handover),
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Former {
    pub(super) id: String,
    pub(super) aliases: BTreeMap<String, EndpointSettings>,
}

#[derive(Debug)]
pub(crate) struct Record {
    pub(super) id: String,
    pub(crate) container_name: String,
    pub(super) name: String,
    pub(super) position: usize,
    pub(super) stage: Option<Stage>,
    former: Option<Former>,
}

impl Record {
    fn read<'held>(project: &Project, NamedContainer { name: container_name, id, labels }: NamedContainer<'held>) -> Option<(&'held str, Self)> {
        let (transaction, position, stage, name) = match container_name.strip_prefix(&staged_prefix(project)) {
            Some(staged) => {
                let [transaction, stage, position, name] = staged.splitn(4, '.').collect_array()?;
                (transaction, position, Some(stage.parse().ok()?), name)
            }
            None => {
                let (transaction, position) = project.namespace.value(labels, Label::Replacement)?.split_once('.')?;
                (transaction, position, None, container_name)
            }
        };
        let former = project.namespace.value(labels, Label::Predecessor).and_then(|recorded| decode("aliases of a former container", recorded.as_bytes()).ok());
        Some((transaction, Self { id: id?.to_owned(), container_name: container_name.to_owned(), name: name.to_owned(), position: position.parse().ok()?, stage, former }))
    }

    pub(super) const fn is_candidate(&self) -> bool { matches!(self.stage, None | Some(Stage::Incoming)) }

    pub(crate) const fn was_running(&self) -> bool { matches!(self.stage, Some(Stage::Running)) }
}

#[derive(Debug)]
pub(crate) struct Transaction {
    pub(crate) id: String,
    pub(crate) records: Vec<Record>,
    left: Option<Handover>,
}

impl Transaction {
    pub(crate) fn read<'held>(project: &Project, containers: impl IntoIterator<Item = NamedContainer<'held>>) -> Vec<Self> {
        let containers = containers.into_iter().collect::<Vec<_>>();
        let (installed, mut staged): (Vec<_>, Vec<_>) = containers.iter().filter_map(|held| Record::read(project, *held)).partition(|(_, record)| record.stage.is_none());
        if staged.is_empty() {
            return Vec::new();
        }
        let retained = retained_name(project, "");
        let successors = installed.iter().filter(|(_, record)| !record.name.starts_with(&retained));
        let receipts = successors.filter_map(|(transaction, record)| Some((record.former.as_ref()?.id.as_str(), (*transaction, record.position)))).collect::<HashMap<_, _>>();
        for (transaction, record) in staged.iter_mut().filter(|(_, record)| !record.is_candidate()) {
            if let Some(&receipt) = receipts.get(record.id.as_str()) {
                (*transaction, record.position) = receipt;
            }
        }
        let names = containers.into_iter().filter_map(|held| Some((held.id?, held.name))).into_group_map();
        let departed = |Former { id, .. }: &Former| match names.get(id.as_str()) {
            None => Some(Handover::Complete),
            Some(held) => held.contains(&retained_name(project, id).as_str()).then_some(Handover::Archive),
        };
        let read = installed.into_iter().chain(staged).into_group_map();
        let unsettled = read.into_iter().filter(|(_, records)| records.iter().any(|record| record.stage.is_some()));
        let transactions = unsettled.map(|(id, mut records)| {
            records.sort_by_key(|record| record.position);
            let left = records.iter().filter(|record| record.is_candidate()).find_map(|record| departed(record.former.as_ref()?));
            Self { id: id.to_owned(), records, left }
        });
        transactions.sorted_by(|one, other| one.id.cmp(&other.id)).collect()
    }

    pub(crate) fn phase(&self) -> Phase {
        let has_any = |stage| self.records.iter().any(|record| record.stage == stage);
        match self.left {
            _ if !has_any(None) => Phase::Preparing,
            Some(handover) => Phase::Leaving(handover),
            None if self.keeps_predecessors() && !has_any(Some(Stage::Incoming)) => Phase::Kept,
            None => Phase::Installed,
        }
    }

    pub(super) fn keeps_predecessors(&self) -> bool { self.id.ends_with("true") }

    pub(crate) fn concerns(&self, name: &str) -> bool { self.id.starts_with(&key(name)) || self.records.iter().any(|record| record.name == name) }

    pub(super) fn is_installed(&self, id: &str) -> bool {
        let is_stranded = self.candidates().next().is_none();
        self.records.iter().any(|record| record.id == id && (is_stranded || record.is_candidate()))
    }

    pub(crate) fn candidates(&self) -> impl DoubleEndedIterator<Item = &Record> { self.records.iter().filter(|record| record.is_candidate()) }

    pub(super) fn predecessors(&self) -> impl DoubleEndedIterator<Item = &Record> { self.records.iter().filter(|record| !record.is_candidate()) }

    pub(super) fn aliases(&self, predecessor: &str) -> Option<&BTreeMap<String, EndpointSettings>> {
        let former = self.candidates().filter_map(|record| record.former.as_ref()).find(|former| former.id == predecessor)?;
        (!former.aliases.is_empty()).then_some(&former.aliases)
    }

    pub(crate) fn name(&self) -> &str { self.candidates().chain(self.predecessors()).next().map_or(&self.id, |record| &record.name) }

    fn survives(&self, record: &Record, handover: Handover) -> bool {
        match (self.phase(), handover) {
            (Phase::Preparing, _) | (_, Handover::RollBack) => !record.is_candidate(),
            (Phase::Installed | Phase::Kept, Handover::Resume) if self.keeps_predecessors() => true,
            _ => record.is_candidate(),
        }
    }

    pub(crate) fn holder(&self, name: &str, handover: Handover) -> Option<&Record> {
        self.records.iter().filter(|record| record.name == name && self.survives(record, handover)).max_by_key(|record| record.is_candidate())
    }

    pub(crate) fn released(&self, handover: Handover) -> impl Iterator<Item = &str> { self.records.iter().filter(move |record| !self.survives(record, handover)).map(|record| record.id.as_str()) }

    pub(super) fn conflict(&self, owner: ConflictOwner) -> DockerError { Conflict { name: self.name().to_owned(), owner }.into() }

    pub(crate) fn superseded(&self, serving: &BTreeSet<String>, retention: Retention, serves: bool) -> Result<Handover, DockerError> {
        let [current, previous] = [true, false].map(|candidate| self.records.iter().any(|record| record.is_candidate() == candidate && serving.contains(&record.id)));
        match (current, previous, retention) {
            (true, true, _) => Err(self.conflict(ConflictOwner::Serving)),
            (true, false, Retention::Remove) => Ok(Handover::Complete),
            (true, false, Retention::Keep | Retention::KeepRunning) => Ok(Handover::Archive),
            (false, false, Retention::Remove) if serves => Ok(Handover::Complete),
            (false, ..) => Ok(Handover::RollBack),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn key(name: &str) -> String { sha256(name.as_bytes()).digest().to_owned() }

pub(super) fn transaction_id(name: &str, retention: Retention) -> String { format!("{}-{}-{}", key(name), Uuid::new_v4().simple(), retention != Retention::Remove) }

fn staged_prefix(project: &Project) -> String { format!("{}.replacement.", project.namespace) }

pub(super) fn staged_name(project: &Project, transaction: &str, stage: Stage, position: usize, name: &str) -> String { format!("{}{transaction}.{stage}.{position}.{name}", staged_prefix(project)) }

pub(super) fn retained_name(project: &Project, id: &str) -> String { format!("{}.retained.{id}", project.namespace) }

impl Docker {
    pub(super) async fn transactions(&self, project: &Project) -> Result<Vec<Transaction>, DockerError> {
        self.orphans_finished(project).await?;
        self.read_transactions(project).await
    }

    pub(super) async fn read_transactions(&self, project: &Project) -> Result<Vec<Transaction>, DockerError> {
        let containers = self.project_containers(project).await?;
        let own = containers.iter().filter(|held| project.matches(held.labels.as_ref())).filter_map(|held| held.id.as_ref()).collect::<BTreeSet<_>>();
        let transactions = Transaction::read(project, containers.iter().flat_map(NamedContainer::listed));
        Ok(transactions.into_iter().filter(|transaction| transaction.records.iter().any(|record| own.contains(&record.id))).collect())
    }
}

impl Project {
    #[must_use]
    pub fn runs_currently(&self, held: &ContainerSummary) -> bool {
        let aside = [staged_prefix(self), retained_name(self, "")];
        self.owns(held.labels.as_ref()) && names(held).any(|name| !aside.iter().any(|prefix| name.starts_with(prefix)))
    }

    #[must_use]
    pub fn retains(&self, held: &ContainerSummary) -> bool { self.owns(held.labels.as_ref()) && names(held).any(|name| name.starts_with(&retained_name(self, ""))) }
}

impl Observation {
    #[must_use]
    pub fn replacing(&self, project: &Project) -> BTreeSet<String> {
        let transactions = Transaction::read(project, self.containers.iter().filter_map(NamedContainer::inspected));
        transactions.into_iter().flat_map(|transaction| transaction.records).map(|record| record.container_name).collect()
    }
}
