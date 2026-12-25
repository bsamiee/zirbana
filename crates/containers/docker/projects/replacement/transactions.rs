use std::collections::{BTreeSet, HashMap};

use bollard::models::ContainerSummary;
use hmac_sha256::Hash;
use itertools::Itertools;
use uuid::Uuid;

use crate::client::Docker;
use crate::containers::{labels, name_of};
use crate::errors::{Conflict, ConflictOwner, DockerError};
use crate::projects::replacement::{Handover, Retention};
use crate::projects::{Label, Observation, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
pub(super) enum Stage {
    Incoming,
    Running,
    Stopped,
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
    pub(super) const fn is_candidate(&self) -> bool { matches!(self.stage, None | Some(Stage::Incoming)) }

    pub(crate) fn was_running(&self) -> bool { self.stage == Some(Stage::Running) }
}

#[derive(Debug)]
pub(crate) struct Transaction {
    pub(super) id: String,
    pub(crate) records: Vec<Record>,
}

impl Transaction {
    pub(super) fn identify(name: &str, predecessors: usize, retention: Retention) -> String { format!("{}-{}-{predecessors}-{}", key(name), Uuid::new_v4().simple(), retention != Retention::Remove) }

    pub(crate) fn read<'held>(project: &Project, containers: impl IntoIterator<Item = (&'held str, Option<&'held str>, Option<&'held HashMap<String, String>>)>) -> Vec<Self> {
        let prefix = staged_prefix(project);
        let read = containers.into_iter().filter_map(|(address, id, labels)| {
            let (transaction, position, stage, name) = match address.strip_prefix(&prefix) {
                Some(staged) => {
                    let [transaction, stage, position, name] = staged.splitn(4, '.').collect_array()?;
                    (transaction, position, Some(stage.parse().ok()?), name)
                }
                None => project.namespace.value(labels, Label::Replacement)?.split_once('.').map(|(transaction, position)| (transaction, position, None, address))?,
            };
            Some((transaction, Record { id: id?.to_owned(), address: address.to_owned(), name: name.to_owned(), position: position.parse().ok()?, stage }))
        });
        let transactions = read.into_group_map().into_iter().filter(|(_, records)| records.iter().any(|record| record.stage.is_some()));
        transactions
            .map(|(id, records)| Self { id: id.to_owned(), records: records.into_iter().sorted_by_key(|record| record.position).collect() })
            .sorted_by(|one, other| one.id.cmp(&other.id))
            .collect()
    }

    pub(crate) fn concerns(&self, name: &str) -> bool { self.id.starts_with(&key(name)) || self.records.iter().any(|record| record.name == name) }

    pub(crate) fn is_installed(&self) -> bool { self.records.iter().any(|record| record.stage.is_none()) }

    pub(crate) fn has_lost_predecessors(&self) -> bool {
        self.is_installed() && self.id.rsplit('-').nth(1).and_then(|stated| stated.parse().ok()).is_some_and(|stated: usize| self.predecessors().count() < stated)
    }

    pub(super) fn keeps_predecessors(&self) -> bool { self.id.ends_with("true") }

    pub(crate) fn is_kept(&self) -> bool { self.keeps_predecessors() && self.is_installed() && !self.records.iter().any(|record| record.stage == Some(Stage::Incoming)) }

    pub(crate) fn candidates(&self) -> impl DoubleEndedIterator<Item = &Record> { self.records.iter().filter(|record| record.is_candidate()) }

    pub(super) fn predecessors(&self) -> impl DoubleEndedIterator<Item = &Record> { self.records.iter().filter(|record| !record.is_candidate()) }

    pub(crate) fn name(&self) -> &str { self.candidates().chain(self.predecessors()).next().map_or(&self.id, |record| &record.name) }

    fn survives(&self, record: &Record, handover: Handover) -> bool { record.is_candidate() == (handover != Handover::RollBack && self.is_installed()) }

    pub(crate) fn holder(&self, name: &str, handover: Handover) -> Option<&Record> { self.records.iter().find(|record| record.name == name && self.survives(record, handover)) }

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

fn key(name: &str) -> String { hex::encode(Hash::hash(name.as_bytes())) }

fn staged_prefix(project: &Project) -> String { format!("{}.replacement.", project.namespace) }

pub(super) fn staged_address(project: &Project, transaction: &str, stage: Stage, position: usize, name: &str) -> String { format!("{}{transaction}.{stage}.{position}.{name}", staged_prefix(project)) }

pub(super) fn retained_address(project: &Project, id: &str) -> String { format!("{}.retained.{id}", project.namespace) }

impl Docker {
    pub(super) async fn transactions(&self, project: &Project) -> Result<Vec<Transaction>, DockerError> {
        let containers = self.project_containers(project).await?;
        let scoped = containers.iter().filter(|held| project.matches(held.labels.as_ref())).filter_map(|held| held.id.as_ref()).collect::<BTreeSet<_>>();
        let named = containers.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held.id.as_deref(), held.labels.as_ref())));
        Ok(Transaction::read(project, named).into_iter().filter(|transaction| transaction.records.iter().any(|record| scoped.contains(&record.id))).collect())
    }
}

impl Project {
    #[must_use]
    pub fn runs_currently(&self, held: &ContainerSummary) -> bool {
        let aside = [staged_prefix(self), retained_address(self, "")];
        self.owns(held.labels.as_ref()) && held.names.iter().flatten().any(|name| !aside.iter().any(|prefix| name.trim_start_matches('/').starts_with(prefix)))
    }

    #[must_use]
    pub fn retains(&self, held: &ContainerSummary) -> bool {
        self.owns(held.labels.as_ref()) && held.names.iter().flatten().any(|name| name.trim_start_matches('/').starts_with(&retained_address(self, "")))
    }
}

impl Observation {
    #[must_use]
    pub fn replacing(&self, project: &Project) -> BTreeSet<String> {
        let containers = self.containers.iter().filter_map(|held| Some((name_of(held)?, held.id.as_deref(), labels(held))));
        Transaction::read(project, containers).into_iter().flat_map(|transaction| transaction.records).map(|record| record.address).collect()
    }
}
