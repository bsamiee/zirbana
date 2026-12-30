use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerSummary, EndpointSettings};
use futures::future::OptionFuture;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_registry::sha256;

use super::{Replacement, Stage};
use crate::client::Docker;
use crate::containers::succession::Order;
use crate::containers::{Container, names};
use crate::errors::{DockerError, decode};
use crate::ownership::{Label, Project};
use crate::projects::Observation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(in crate::projects) struct NamedContainer<'container> {
    pub(in crate::projects) name: &'container str,
    pub(in crate::projects) id: Option<&'container str>,
    pub(in crate::projects) labels: Option<&'container HashMap<String, String>>,
}

impl<'container> NamedContainer<'container> {
    pub(in crate::projects) fn listed(summary: &'container ContainerSummary) -> impl Iterator<Item = Self> {
        names(summary).map(|name| Self { name, id: summary.id.as_deref(), labels: summary.labels.as_ref() })
    }
}

impl<'container> From<&'container Container> for NamedContainer<'container> {
    fn from(container: &'container Container) -> Self { Self { name: &container.name, id: Some(&container.id), labels: container.labels() } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "kebab-case")]
#[from_str(rename_all = "kebab-case")]
pub(in crate::projects) enum Role {
    Installed,
    Incoming,
    Copy,
    StartFirst,
    StopFirst,
    Stopped,
}

impl Role {
    pub(in crate::projects) const fn order(self) -> Option<Order> {
        match self {
            Self::StartFirst => Some(Order::StartFirst),
            Self::StopFirst => Some(Order::StopFirst),
            Self::Installed | Self::Incoming | Self::Copy | Self::Stopped => None,
        }
    }

    const fn is_successor(self) -> bool {
        match self {
            Self::Installed | Self::Incoming | Self::Copy => true,
            Self::StartFirst | Self::StopFirst | Self::Stopped => false,
        }
    }
}

impl From<Option<Order>> for Role {
    fn from(order: Option<Order>) -> Self {
        match order {
            Some(Order::StartFirst) => Self::StartFirst,
            Some(Order::StopFirst) => Self::StopFirst,
            None => Self::Stopped,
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
    pub(super) keeps_predecessor: bool,
    pub(super) predecessor: Option<Former>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) renews: Vec<String>,
}

impl Receipt {
    pub(super) fn read(project: &Project, labels: Option<&HashMap<String, String>>) -> Option<Self> {
        decode("replacement of a container", project.namespace.value(labels, Label::Replacement)?.as_bytes()).ok()
    }
}

#[derive(Debug)]
pub(in crate::projects) struct Record {
    pub(in crate::projects) id: String,
    pub(in crate::projects) name: String,
    pub(in crate::projects) role: Role,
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
        let receipt = Receipt::read(project, labels);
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
        let Receipt { transaction, position, predecessor, .. } = self.receipt.as_ref().filter(|_| self.record.role == Role::Installed)?;
        Some((predecessor.as_ref()?.id.clone(), (transaction.clone(), *position)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn key(name: &str) -> String { sha256(name.as_bytes()).digest().to_owned() }

pub(super) fn transaction_id(name: &str) -> String { format!("{}-{}", key(name), Uuid::new_v4().simple()) }

fn aside_prefix(project: &Project) -> String { format!("{}.", project.namespace.key(Label::Replacement)) }

pub(super) fn aside_name(project: &Project, transaction: &str, role: Role, position: usize, name: &str) -> String { format!("{}{transaction}.{role}.{position}.{name}", aside_prefix(project)) }

impl Project {
    #[must_use]
    pub fn runs_currently(&self, container: &ContainerSummary) -> bool {
        let aside = aside_prefix(self);
        self.owns(container.labels.as_ref()) && names(container).any(|name| !name.starts_with(&aside))
    }
}

// --- [READING]

impl Replacement {
    pub(in crate::projects) fn read<'container>(project: &Project, containers: impl IntoIterator<Item = NamedContainer<'container>>) -> Vec<Self> {
        let containers = containers.into_iter().collect::<Vec<_>>();
        let present = containers.iter().filter_map(|container| container.id).collect::<BTreeSet<_>>();
        let entries = containers.iter().filter_map(|container| Entry::read(project, *container)).collect::<Vec<_>>();
        let claims = entries.iter().filter_map(Entry::claim).collect::<HashMap<_, _>>();
        let placed = entries.into_iter().map(|Entry { transaction, record, receipt }| match claims.get(&record.id) {
            Some((claiming, position)) if !record.role.is_successor() => (claiming.clone(), (Record { position: *position, ..record }, receipt)),
            _ => (transaction, (record, receipt)),
        });
        placed.into_group_map().into_iter().filter_map(|(id, parts)| Self::new(id, parts, &present)).sorted_by(|one, other| one.id.cmp(&other.id)).collect()
    }

    fn new(id: String, mut parts: Vec<(Record, Option<Receipt>)>, present: &BTreeSet<&str>) -> Option<Self> {
        parts.iter().any(|(record, _)| record.role != Role::Installed).then_some(())?;
        parts.sort_by_key(|(record, _)| record.position);
        let (successors, predecessors): (Vec<_>, Vec<_>) = parts.into_iter().partition(|(record, _)| record.role.is_successor());
        let (successors, receipts): (Vec<_>, Vec<_>) = successors.into_iter().unzip();
        let receipts = receipts.into_iter().flatten().collect::<Vec<Receipt>>();
        let aside = predecessors.iter().map(|(record, _)| record.position).collect::<BTreeSet<_>>();
        let has_left = |receipt: &Receipt| !aside.contains(&receipt.position) && receipt.predecessor.as_ref().is_some_and(|former| !present.contains(former.id.as_str()));
        let stage = match successors.as_slice() {
            [] => Stage::Returning,
            successors if successors.iter().any(|record| record.role != Role::Installed) => Stage::Returning,
            _ if receipts.iter().any(|receipt| has_left(receipt) || !receipt.renews.is_empty()) => Stage::Leaving,
            _ if receipts.iter().any(|receipt| receipt.keeps_predecessor) => Stage::Kept,
            _ => Stage::Ready,
        };
        let mut aliases = receipts.into_iter().filter_map(|receipt| Some((receipt.position, receipt.predecessor?.aliases))).collect::<HashMap<_, _>>();
        let predecessors = predecessors.into_iter().map(|(record, _)| Record { aliases: aliases.remove(&record.position).unwrap_or_default(), ..record }).collect();
        Some(Self { id, stage, successors, predecessors })
    }

    pub(in crate::projects) fn concerns(&self, name: &str) -> bool { self.id.starts_with(&key(name)) || self.records().any(|record| record.name == name) }
}

impl Docker {
    pub async fn renewed(&self, project: &Project, former: &str) -> Result<Option<Container>, DockerError> {
        let listed = self.project_containers(project).await?;
        let renews = |held: &NamedContainer<'_>| project.matches(held.labels) && Receipt::read(project, held.labels).is_some_and(|receipt| receipt.renews.iter().any(|id| id == former));
        let is_in_place = |held: &NamedContainer<'_>| Entry::read(project, *held).is_none_or(|entry| !matches!(entry.record.role, Role::Incoming | Role::Copy));
        let current = listed.iter().flat_map(NamedContainer::listed).find(|held| renews(held) && is_in_place(held));
        OptionFuture::from(current.and_then(|held| held.id).map(|id| self.container(id))).await.unwrap_or(Ok(None))
    }

    pub(super) async fn read_replacements(&self, project: &Project) -> Result<Vec<Replacement>, DockerError> {
        let containers = self.project_containers(project).await?;
        let own = containers.iter().filter(|container| project.matches(container.labels.as_ref())).filter_map(|container| container.id.as_ref()).collect::<BTreeSet<_>>();
        let replacements = Replacement::read(project, containers.iter().flat_map(NamedContainer::listed));
        Ok(replacements.into_iter().filter(|replacement| replacement.records().any(|record| own.contains(&record.id))).collect())
    }
}

impl Observation {
    #[must_use]
    pub fn replacing(&self) -> BTreeSet<String> {
        let replacements = Replacement::read(&self.project, self.containers.iter().map(Into::into));
        let replacing = replacements.iter().flat_map(Replacement::records).map(|record| record.id.as_str()).collect::<BTreeSet<_>>();
        self.containers.iter().filter(|container| replacing.contains(container.id.as_str())).map(|container| container.name.clone()).collect()
    }
}
