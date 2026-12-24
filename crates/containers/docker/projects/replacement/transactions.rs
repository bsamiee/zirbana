use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::ContainerSummary;
use hmac_sha256::Hash;
use itertools::Itertools;

use crate::containers::{labels, name_of};
use crate::errors::{Conflict, ConflictOwner, DockerError};
use crate::projects::replacement::{Handover, Retention};
use crate::projects::{Label, Observation, Project};

// --- [TYPES] ---------------------------------------------------------------------------

type Named<'held> = (&'held str, Option<&'held str>, Option<&'held HashMap<String, String>>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
pub(super) enum Phase {
    Active,
    Incoming,
    Running,
    Stopped,
    Committed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display("{position}.{total}.{started}.{kept}")]
pub(super) struct Mark {
    pub(super) position: usize,
    pub(super) total: usize,
    pub(super) started: bool,
    pub(super) kept: bool,
}

impl Mark {
    fn read(label: &str) -> Option<(&str, &str, Self)> {
        let [key, token, position, total, started, kept] = label.split('.').collect_array()?;
        Some((key, token, Self { position: position.parse().ok()?, total: total.parse().ok()?, started: started.parse().ok()?, kept: kept.parse().ok()? }))
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Record<'held> {
    id: Option<&'held str>,
    address: &'held str,
    pub(super) name: &'held str,
    pub(super) phase: Phase,
    pub(super) position: usize,
    mark: Option<Mark>,
}

impl<'held> Record<'held> {
    fn read(prefix: &str, id: Option<&'held str>, address: &'held str, label: Option<&'held str>) -> Option<(&'held str, (&'held str, Self))> {
        let marked = label.and_then(Mark::read);
        let mark = marked.map(|(.., mark)| mark);
        match address.strip_prefix(prefix) {
            Some(staged) => {
                let [key, token, phase, position, name] = staged.splitn(5, '.').collect_array()?;
                Some((key, (token, Self { id, address, name, phase: phase.parse().ok()?, position: position.parse().ok()?, mark })))
            }
            None => marked.map(|(key, token, active)| (key, (token, Self { id, address, name: address, phase: Phase::Active, position: active.position, mark }))),
        }
    }

    pub(super) fn id(&self) -> Result<&'held str, DockerError> { self.id.ok_or_else(|| DockerError::missing(format!("ID of container {}", self.address))) }

    pub(super) fn starts(&self) -> bool { self.phase == Phase::Active && self.mark.is_some_and(|mark| mark.started) }

    pub(super) const fn is_candidate(&self) -> bool { matches!(self.phase, Phase::Active | Phase::Incoming) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Settlement {
    Kept,
    Commit,
    Finish,
    Restore,
}

pub(crate) struct Transaction<'held> {
    pub(super) key: &'held str,
    pub(super) token: &'held str,
    pub(crate) settlement: Settlement,
    pub(super) records: Vec<Record<'held>>,
}

impl<'held> Transaction<'held> {
    fn new(key: &'held str, records: Vec<(&'held str, Record<'held>)>) -> Option<Self> {
        let token = records.iter().filter(|(_, record)| record.phase != Phase::Active).map(|(token, _)| *token).all_equal_value().ok()?;
        let records = records.into_iter().filter(|(held, _)| *held == token).map(|(_, record)| record).sorted_by_key(|record| record.position).collect::<Vec<_>>();
        let [active, incoming, running, stopped, committed] =
            [Phase::Active, Phase::Incoming, Phase::Running, Phase::Stopped, Phase::Committed].map(|phase| records.iter().filter(|record| record.phase == phase).count());
        let candidates = records.iter().filter(|record| record.is_candidate());
        let whole = active > 0
            && candidates.clone().all(|record| record.mark.is_some_and(|mark| mark.total == active + incoming))
            && candidates.clone().map(|record| (record.position, record.name)).all_unique();
        let kept = candidates.clone().all(|record| record.mark.is_some_and(|mark| mark.kept));
        let settlement = match (committed, incoming, running + stopped) {
            (1, 0, _) if whole => Settlement::Commit,
            (0, 0, 1..) if whole && kept => Settlement::Kept,
            (0, _, 0) if whole => Settlement::Finish,
            (0, ..) => Settlement::Restore,
            _ => return None,
        };
        Some(Self { key, token, settlement, records })
    }

    pub(super) fn predecessors(&self) -> impl DoubleEndedIterator<Item = &Record<'held>> { self.records.iter().filter(|record| !record.is_candidate()) }

    fn survives(&self, record: &Record<'held>, handover: Handover) -> bool { record.is_candidate() != (handover == Handover::RollBack || self.settlement == Settlement::Restore) }

    pub(crate) fn holder(&self, name: &str, handover: Handover) -> Option<(&'held str, bool)> {
        self.records.iter().find(|record| record.name == name && self.survives(record, handover)).map(|record| (record.address, record.phase == Phase::Running))
    }

    pub(crate) fn released(&self, handover: Handover) -> impl Iterator<Item = &'held str> { self.records.iter().filter(move |record| !self.survives(record, handover)).filter_map(|record| record.id) }

    pub(crate) fn addresses(&self) -> impl Iterator<Item = &'held str> { self.records.iter().map(|record| record.address) }

    pub(crate) fn name(&self) -> Option<&'held str> { self.records.iter().min_by_key(|record| !record.is_candidate()).map(|record| record.name) }

    pub(crate) fn superseded(&self, serving: &BTreeSet<String>, retention: Retention, serves: bool) -> Result<Handover, DockerError> {
        let [current, previous] = [true, false].map(|candidate| self.records.iter().any(|record| record.is_candidate() == candidate && record.id.is_some_and(|id| serving.contains(id))));
        match (current, previous, retention) {
            (true, true, _) => Err(Conflict { name: self.name().unwrap_or_default().to_owned(), owner: ConflictOwner::Serving }.into()),
            (true, false, Retention::Remove) => Ok(Handover::Complete),
            (true, false, Retention::Keep | Retention::KeepRunning) => Ok(Handover::Archive),
            (false, false, Retention::Remove) if serves => Ok(Handover::Complete),
            (false, ..) => Ok(Handover::RollBack),
        }
    }
}

#[derive(Default)]
pub(crate) struct Transactions<'held>(pub(super) BTreeMap<&'held str, Option<Transaction<'held>>>);

impl<'held> Transactions<'held> {
    pub(crate) fn read(project: &Project, containers: impl IntoIterator<Item = Named<'held>>) -> Self {
        Self(staged(project, containers).map(|(key, held)| (key, Transaction::new(key, held))).collect())
    }

    pub(super) fn listed(project: &Project, containers: &'held [ContainerSummary]) -> Self {
        let named = containers.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held.id.as_deref(), held.labels.as_ref())));
        Self::read(project, named)
    }

    pub(crate) fn of(&self, name: &str) -> Result<Option<&Transaction<'held>>, DockerError> {
        match self.0.get(key(name).as_str()) {
            Some(None) => Err(Conflict { name: name.to_owned(), owner: ConflictOwner::Replacement }.into()),
            Some(held) => Ok(held.as_ref()),
            None => Ok(self.0.values().flatten().find(|transaction| transaction.records.iter().any(|record| record.name == name))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn staged<'held>(project: &Project, containers: impl IntoIterator<Item = Named<'held>>) -> impl Iterator<Item = (&'held str, Vec<(&'held str, Record<'held>)>)> {
    let prefix = prefix(project);
    let records = containers.into_iter().filter_map(|(address, id, labels)| Record::read(&prefix, id, address, project.label(labels, Label::Replacement)));
    records.into_group_map().into_iter().filter(|(_, records)| records.iter().any(|(_, record)| record.phase != Phase::Active))
}

fn prefix(project: &Project) -> String { format!("{}.replacement.", project.namespace) }

pub(super) fn retained_address(project: &Project, id: &str) -> String { format!("{}.retained.{id}", project.namespace) }

pub(super) fn key(name: &str) -> String { hex::encode(Hash::hash(name.as_bytes())) }

pub(super) fn address(project: &Project, (key, token): (&str, &str), phase: Phase, position: usize, name: &str) -> String { format!("{}{key}.{token}.{phase}.{position}.{name}", prefix(project)) }

impl Project {
    #[must_use]
    pub fn runs_currently(&self, held: &ContainerSummary) -> bool {
        let staged = [prefix(self), retained_address(self, "")];
        self.owns(held.labels.as_ref()) && held.names.iter().flatten().map(|name| name.trim_start_matches('/')).any(|name| !staged.iter().any(|prefix| name.starts_with(prefix)))
    }
}

impl Observation {
    #[must_use]
    pub fn replacing(&self, project: &Project) -> BTreeSet<&str> {
        let containers = self.containers.iter().filter_map(|held| Some((name_of(held)?, held.id.as_deref(), labels(held))));
        staged(project, containers).flat_map(|(_, records)| records).map(|(_, record)| record.address).collect()
    }
}
