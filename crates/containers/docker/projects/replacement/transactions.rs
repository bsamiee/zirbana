use std::collections::{BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, ContainerSummary};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_registry::sha256;

use crate::client::Docker;
use crate::containers::{labels, name_of, names};
use crate::errors::{Conflict, ConflictOwner, DockerError};
use crate::projects::replacement::{Handover, Retention};
use crate::projects::{Label, Observation, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) struct Named<'held> {
    pub name: &'held str,
    pub id: Option<&'held str>,
    pub labels: Option<&'held HashMap<String, String>>,
}

impl<'held> Named<'held> {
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
    Removing,
    Archiving,
}

impl Stage {
    pub(super) const fn leaving(handover: Handover) -> Option<Self> {
        match handover {
            Handover::Complete => Some(Self::Removing),
            Handover::Archive => Some(Self::Archiving),
            Handover::Resume | Handover::RollBack => None,
        }
    }

    const fn handover(self) -> Option<Handover> {
        match self {
            Self::Removing => Some(Handover::Complete),
            Self::Archiving => Some(Handover::Archive),
            Self::Incoming | Self::Running | Self::Stopped => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Preparing,
    Installed,
    Kept,
    Leaving(Handover),
}

#[derive(Debug)]
pub(crate) struct Record {
    pub(super) id: String,
    pub(crate) address: String,
    pub(super) name: String,
    pub(super) position: usize,
    pub(super) stage: Option<Stage>,
}

impl Record {
    fn read<'held>(project: &Project, Named { name: address, id, labels }: Named<'held>) -> Option<(&'held str, Self)> {
        let (transaction, position, stage, name) = match address.strip_prefix(&staged_prefix(project)) {
            Some(staged) => {
                let [transaction, stage, position, name] = staged.splitn(4, '.').collect_array()?;
                (transaction, position, Some(stage.parse().ok()?), name)
            }
            None => {
                let (transaction, position) = project.namespace.value(labels, Label::Replacement)?.split_once('.')?;
                (transaction, position, None, address)
            }
        };
        Some((transaction, Self { id: id?.to_owned(), address: address.to_owned(), name: name.to_owned(), position: position.parse().ok()?, stage }))
    }

    pub(super) const fn is_candidate(&self) -> bool { matches!(self.stage, None | Some(Stage::Incoming)) }

    pub(crate) const fn was_running(&self) -> bool { matches!(self.stage, Some(Stage::Running | Stage::Removing | Stage::Archiving)) }
}

#[derive(Debug)]
pub(crate) struct Transaction {
    pub(crate) id: String,
    pub(crate) records: Vec<Record>,
}

impl Transaction {
    pub(super) fn begin(name: &str, retention: Retention) -> Self { Self { id: format!("{}-{}-{}", key(name), Uuid::new_v4().simple(), retention != Retention::Remove), records: Vec::new() } }

    pub(crate) fn read<'held>(project: &Project, containers: impl IntoIterator<Item = Named<'held>>) -> Vec<Self> {
        let read = containers.into_iter().filter_map(|held| Record::read(project, held)).into_group_map();
        let unsettled = read.into_iter().filter(|(_, records)| records.iter().any(|record| record.stage.is_some()));
        unsettled
            .map(|(id, records)| Self { id: id.to_owned(), records: records.into_iter().sorted_by_key(|record| record.position).collect() })
            .sorted_by(|one, other| one.id.cmp(&other.id))
            .collect()
    }

    pub(super) fn address(&self, project: &Project, stage: Stage, position: usize, name: &str) -> String { format!("{}{}.{stage}.{position}.{name}", staged_prefix(project), self.id) }

    pub(crate) fn phase(&self) -> Phase {
        let left = self.predecessors().map(|record| record.stage?.handover()).collect::<Option<Vec<_>>>();
        let has_any = |stage| self.records.iter().any(|record| record.stage == stage);
        match left.as_deref() {
            Some([handover, ..]) => Phase::Leaving(*handover),
            _ if !has_any(None) => Phase::Preparing,
            _ if self.keeps_predecessors() && !has_any(Some(Stage::Incoming)) => Phase::Kept,
            _ => Phase::Installed,
        }
    }

    pub(super) fn keeps_predecessors(&self) -> bool { self.id.ends_with("true") }

    pub(crate) fn concerns(&self, name: &str) -> bool { self.id.starts_with(&key(name)) || self.records.iter().any(|record| record.name == name) }

    pub(super) fn installed(&self, id: &str) -> bool { self.candidates().any(|record| record.id == id) }

    pub(crate) fn candidates(&self) -> impl DoubleEndedIterator<Item = &Record> { self.records.iter().filter(|record| record.is_candidate()) }

    pub(super) fn predecessors(&self) -> impl DoubleEndedIterator<Item = &Record> { self.records.iter().filter(|record| !record.is_candidate()) }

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

fn staged_prefix(project: &Project) -> String { format!("{}.replacement.", project.namespace) }

pub(super) fn retained_address(project: &Project, id: &str) -> String { format!("{}.retained.{id}", project.namespace) }

impl Docker {
    pub(super) async fn transactions(&self, project: &Project) -> Result<Vec<Transaction>, DockerError> {
        let containers = self.project_containers(project).await?;
        let own = containers.iter().filter(|held| project.matches(held.labels.as_ref())).filter_map(|held| held.id.as_ref()).collect::<BTreeSet<_>>();
        let mut transactions = Transaction::read(project, containers.iter().flat_map(Named::listed));
        transactions.retain(|transaction| transaction.records.iter().any(|record| own.contains(&record.id)));
        Ok(transactions)
    }
}

impl Project {
    #[must_use]
    pub fn runs_currently(&self, held: &ContainerSummary) -> bool {
        let aside = [staged_prefix(self), retained_address(self, "")];
        self.owns(held.labels.as_ref()) && names(held).any(|name| !aside.iter().any(|prefix| name.starts_with(prefix)))
    }

    #[must_use]
    pub fn retains(&self, held: &ContainerSummary) -> bool { self.owns(held.labels.as_ref()) && names(held).any(|name| name.starts_with(&retained_address(self, ""))) }
}

impl Observation {
    #[must_use]
    pub fn replacing(&self, project: &Project) -> BTreeSet<String> {
        let transactions = Transaction::read(project, self.containers.iter().filter_map(Named::inspected));
        transactions.into_iter().flat_map(|transaction| transaction.records).map(|record| record.address).collect()
    }
}
