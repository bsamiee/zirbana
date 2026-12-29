use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerSummary, EndpointSettings};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_registry::sha256;

use crate::client::Docker;
use crate::containers::{labels, names};
use crate::errors::{DockerError, decode};
use crate::projects::replacement::{Handover, Phase, Replacement, Retention};
use crate::projects::{Container, Label, Observation, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) struct NamedContainer<'container> {
    pub name: &'container str,
    pub id: Option<&'container str>,
    pub labels: Option<&'container HashMap<String, String>>,
}

impl<'container> NamedContainer<'container> {
    pub(crate) fn listed(summary: &'container ContainerSummary) -> impl Iterator<Item = Self> { names(summary).map(|name| Self { name, id: summary.id.as_deref(), labels: summary.labels.as_ref() }) }
}

impl<'container> From<&'container Container> for NamedContainer<'container> {
    fn from(container: &'container Container) -> Self { Self { name: &container.name, id: Some(&container.id), labels: labels(&container.inspection) } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
pub(crate) enum Role {
    Incoming,
    Installed,
    Withdrawn,
    Copy,
    Serving,
    Interrupted,
    Stopped,
}

impl Role {
    const fn is_successor(self) -> bool {
        match self {
            Self::Incoming | Self::Installed | Self::Withdrawn | Self::Copy => true,
            Self::Serving | Self::Interrupted | Self::Stopped => false,
        }
    }

    pub(crate) const fn was_running(self) -> bool {
        match self {
            Self::Serving | Self::Interrupted => true,
            Self::Incoming | Self::Installed | Self::Withdrawn | Self::Copy | Self::Stopped => false,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Former {
    pub(super) id: String,
    pub(super) aliases: BTreeMap<String, EndpointSettings>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Receipt {
    pub(super) transaction: String,
    pub(super) position: usize,
    pub(super) retention: Retention,
    pub(super) predecessor: Option<Former>,
}

#[derive(Debug)]
pub(crate) struct Record {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) role: Role,
    pub(super) position: usize,
    pub(super) aliases: BTreeMap<String, EndpointSettings>,
}

struct Entry {
    transaction: String,
    record: Record,
    receipt: Option<Receipt>,
}

impl Entry {
    fn read(project: &Project, NamedContainer { name: current, id, labels }: NamedContainer<'_>) -> Option<Self> {
        let id = id?.to_owned();
        let receipt = project.namespace.value(labels, Label::Replacement).and_then(|recorded| decode::<Receipt>("replacement of a container", recorded.as_bytes()).ok());
        match current.strip_prefix(&aside_prefix(project)) {
            Some(aside) => {
                let [transaction, role, position, name] = aside.splitn(4, '.').collect_array()?;
                let record = Record { id, name: name.to_owned(), role: role.parse().ok()?, position: position.parse().ok()?, aliases: BTreeMap::new() };
                Some(Self { transaction: transaction.to_owned(), record, receipt: receipt.filter(|receipt| receipt.transaction == transaction) })
            }
            None => receipt.map(|receipt| {
                let record = Record { id, name: current.to_owned(), role: Role::Installed, position: receipt.position, aliases: BTreeMap::new() };
                Self { transaction: receipt.transaction.clone(), record, receipt: Some(receipt) }
            }),
        }
    }

    fn claim(&self) -> Option<(String, (String, usize))> {
        let Receipt { transaction, position, predecessor, .. } = self.receipt.as_ref()?;
        Some((predecessor.as_ref()?.id.clone(), (transaction.clone(), *position)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn key(name: &str) -> String { sha256(name.as_bytes()).digest().to_owned() }

pub(super) fn transaction_id(name: &str) -> String { format!("{}-{}", key(name), Uuid::new_v4().simple()) }

fn aside_prefix(project: &Project) -> String { format!("{}.", project.namespace.key(Label::Replacement)) }

pub(super) fn aside_name(project: &Project, transaction: &str, role: Role, position: usize, name: &str) -> String { format!("{}{transaction}.{role}.{position}.{name}", aside_prefix(project)) }

pub(super) fn retained_name(project: &Project, id: &str) -> String { format!("{}.retained.{id}", project.namespace) }

impl Project {
    #[must_use]
    pub fn runs_currently(&self, container: &ContainerSummary) -> bool {
        let aside = [aside_prefix(self), retained_name(self, "")];
        self.owns(container.labels.as_ref()) && names(container).any(|name| !aside.iter().any(|prefix| name.starts_with(prefix)))
    }

    #[must_use]
    pub fn retains(&self, container: &ContainerSummary) -> bool { self.owns(container.labels.as_ref()) && names(container).any(|name| name.starts_with(&retained_name(self, ""))) }
}

// --- [READING]

impl Replacement {
    pub(crate) fn read<'container>(project: &Project, containers: impl IntoIterator<Item = NamedContainer<'container>>) -> Vec<Self> {
        let containers = containers.into_iter().collect::<Vec<_>>();
        let names = containers.iter().filter_map(|container| Some((container.id?, container.name))).into_group_map();
        let left = |Former { id, .. }: &Former| match names.get(id.as_str()) {
            None => Some(Handover::Complete),
            Some(names) => names.contains(&retained_name(project, id).as_str()).then_some(Handover::Archive),
        };
        let entries = containers.iter().filter_map(|container| Entry::read(project, *container)).collect::<Vec<_>>();
        let retained = retained_name(project, "");
        let installed = entries.iter().filter(|entry| entry.record.role == Role::Installed && !entry.record.name.starts_with(&retained));
        let claims = installed.filter_map(Entry::claim).collect::<HashMap<_, _>>();
        let placed = entries.into_iter().map(|Entry { transaction, record, receipt }| match claims.get(&record.id) {
            Some((claiming, position)) if !record.role.is_successor() => (claiming.clone(), (Record { position: *position, ..record }, receipt)),
            _ => (transaction, (record, receipt)),
        });
        placed.into_group_map().into_iter().filter_map(|(id, parts)| Self::new(id, parts, left)).sorted_by(|one, other| one.id.cmp(&other.id)).collect()
    }

    fn new(id: String, mut parts: Vec<(Record, Option<Receipt>)>, left: impl Fn(&Former) -> Option<Handover>) -> Option<Self> {
        let is_installed = |record: &Record| record.role == Role::Installed;
        parts.iter().any(|(record, _)| !is_installed(record)).then_some(())?;
        parts.sort_by_key(|(record, _)| record.position);
        let (successors, predecessors): (Vec<_>, Vec<_>) = parts.into_iter().partition(|(record, _)| record.role.is_successor());
        let (successors, receipts): (Vec<_>, Vec<_>) = successors.into_iter().unzip();
        let receipts = receipts.into_iter().flatten().collect::<Vec<_>>();
        let next = receipts.first().map_or(Handover::Keep, |receipt| receipt.retention.handover());
        let is_aside = |position: usize| predecessors.iter().any(|(record, _)| record.position == position);
        let begun = receipts.iter().filter(|receipt| !is_aside(receipt.position)).find_map(|receipt| left(receipt.predecessor.as_ref()?));
        let phase = match begun {
            _ if !successors.iter().any(is_installed) || successors.iter().any(|record| record.role == Role::Withdrawn) => Phase::Leaving(Handover::RollBack),
            Some(begun) => Phase::Leaving(begun),
            None if next == Handover::Keep && successors.iter().all(is_installed) => Phase::Kept,
            None => Phase::Installed(next),
        };
        let mut aliases = receipts.into_iter().filter_map(|receipt| Some((receipt.position, receipt.predecessor?.aliases))).collect::<HashMap<_, _>>();
        let predecessors = predecessors.into_iter().map(|(record, _)| Record { aliases: aliases.remove(&record.position).unwrap_or_default(), ..record }).collect();
        Some(Self { id, phase, successors, predecessors })
    }

    pub(crate) fn concerns(&self, name: &str) -> bool { self.id.starts_with(&key(name)) || self.records().any(|record| record.name == name) }
}

impl Docker {
    pub(super) async fn read_replacements(&self, project: &Project) -> Result<Vec<Replacement>, DockerError> {
        let containers = self.project_containers(project).await?;
        let own = containers.iter().filter(|container| project.matches(container.labels.as_ref())).filter_map(|container| container.id.as_ref()).collect::<BTreeSet<_>>();
        let replacements = Replacement::read(project, containers.iter().flat_map(NamedContainer::listed));
        Ok(replacements.into_iter().filter(|replacement| replacement.records().any(|record| own.contains(&record.id))).collect())
    }
}

impl Observation {
    #[must_use]
    pub fn replacing(&self, project: &Project) -> BTreeSet<String> {
        let current = self.current();
        let replacements = Replacement::read(project, current.iter().map(Into::into));
        let replacing = replacements.iter().flat_map(Replacement::records).map(|record| record.id.as_str()).collect::<BTreeSet<_>>();
        current.iter().filter(|container| replacing.contains(container.id.as_str())).map(|container| container.name.clone()).collect()
    }
}
