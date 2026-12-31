use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::ContainerSummary;
use futures::future::OptionFuture;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_registry::sha256;

use super::{Handover, Replacement, Stage};
use crate::client::ProjectClient;
use crate::containers::succession::Order;
use crate::containers::{Container, names};
use crate::errors::{DockerError, decode};
use crate::ownership::{Label, Project};
use crate::projects::Observation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    Installed,
    Incoming,
    Copy,
    Former(Option<Order>),
}

impl Role {
    const NAMES: [(&str, Self); 5] = [
        ("incoming", Self::Incoming),
        ("copy", Self::Copy),
        ("start-first", Self::Former(Some(Order::StartFirst))),
        ("stop-first", Self::Former(Some(Order::StopFirst))),
        ("stopped", Self::Former(None)),
    ];

    fn named(text: &str) -> Option<Self> { Self::NAMES.iter().find(|(name, _)| *name == text).map(|(_, role)| *role) }
}

impl fmt::Display for Role {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { Self::NAMES.iter().filter(|(_, role)| role == self).try_for_each(|(name, _)| out.write_str(name)) }
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Receipt {
    pub(super) transaction: String,
    pub(super) position: usize,
    pub(super) keeps_predecessor: bool,
    pub(super) predecessor: Option<String>,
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
    pub(super) role: Role,
    pub(super) position: usize,
    transaction: String,
    receipt: Option<Receipt>,
    is_own: bool,
}

impl Record {
    fn read(project: &Project, id: &str, name: &str, labels: Option<&HashMap<String, String>>) -> Option<Self> {
        let receipt = Receipt::read(project, labels);
        let (transaction, role, position, name) = match name.strip_prefix(&aside_prefix(project)) {
            Some(aside) => {
                let [transaction, role, position, name] = aside.splitn(4, '.').collect_array()?;
                (transaction.to_owned(), Role::named(role)?, position.parse().ok()?, name)
            }
            None => receipt.as_ref().map(|receipt| (receipt.transaction.clone(), Role::Installed, receipt.position, name))?,
        };
        Some(Self { id: id.to_owned(), name: name.to_owned(), role, position, transaction, receipt, is_own: project.matches(labels) })
    }

    pub(in crate::projects) fn inspected(project: &Project, container: &Container) -> Option<Self> { Self::read(project, &container.id, &container.name, container.labels()) }

    fn listed(project: &Project, held: &ContainerSummary) -> impl Iterator<Item = Self> { names(held).filter_map(move |name| Self::read(project, held.id.as_deref()?, name, held.labels.as_ref())) }

    fn renews(&self) -> impl Iterator<Item = &String> { self.receipt.iter().flat_map(|receipt| &receipt.renews) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn key(name: &str) -> String { sha256(name.as_bytes()).digest().to_owned() }

pub(super) fn transaction_id(name: &str) -> String { format!("{}-{}", key(name), Uuid::new_v4().simple()) }

fn aside_prefix(project: &Project) -> String { format!("{}.", project.namespace.key(Label::Replacement)) }

pub(super) fn aside_name(project: &Project, transaction: &str, role: Role, position: usize, name: &str) -> String { format!("{}{transaction}.{role}.{position}.{name}", aside_prefix(project)) }

impl Project {
    pub fn runs_currently(&self, container: &ContainerSummary) -> bool {
        let aside = aside_prefix(self);
        self.owns(container.labels.as_ref()) && names(container).any(|name| !name.starts_with(&aside))
    }
}

// --- [READING]

impl Replacement {
    pub(in crate::projects) fn read(records: impl IntoIterator<Item = Record>) -> Vec<Self> {
        let records = records.into_iter().collect::<Vec<_>>();
        let installed = records.iter().filter(|record| record.role == Role::Installed).filter_map(|record| record.receipt.as_ref());
        let claims = installed.flat_map(|receipt| receipt.predecessor.iter().chain(&receipt.renews).map(|former| (former.clone(), (receipt.transaction.clone(), receipt.position))));
        let claims = claims.collect::<HashMap<_, _>>();
        let placed = records.into_iter().map(|record| {
            let claim = iter::once(&record.id).chain(record.renews()).find_map(|id| claims.get(id));
            match claim {
                Some((transaction, position)) if matches!(record.role, Role::Former(_)) => Record { position: *position, transaction: transaction.clone(), ..record },
                Some(_) | None => record,
            }
        });
        let grouped = placed.map(|record| (record.transaction.clone(), record)).into_group_map();
        grouped.into_iter().collect::<BTreeMap<_, _>>().into_iter().filter_map(|(id, records)| Self::new(id, records)).collect()
    }

    fn new(id: String, mut records: Vec<Record>) -> Option<Self> {
        records.iter().any(|record| record.role != Role::Installed).then_some(())?;
        records.sort_by_key(|record| record.position);
        let (predecessors, successors): (Vec<_>, Vec<_>) = records.into_iter().partition(|record| matches!(record.role, Role::Former(_)));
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

    pub(in crate::projects) fn concerns(&self, name: &str) -> bool { self.id.starts_with(&key(name)) || self.records().any(|record| record.name == name) }
}

impl ProjectClient {
    pub async fn current(&self, id: &str) -> Result<Option<Container>, DockerError> {
        let held = self.container(id).await?;
        if held.is_some() {
            return Ok(held);
        }
        let listed = self.summaries().await?;
        let is_copy = |record: &Record| record.is_own && !matches!(record.role, Role::Incoming | Role::Copy) && record.renews().any(|former| former == id);
        let copy = listed.iter().flat_map(|held| Record::listed(&self.project, held)).find(is_copy);
        OptionFuture::from(copy.map(async |copy| self.container(&copy.id).await)).await.unwrap_or(Ok(None))
    }

    pub(super) async fn read_replacements(&self) -> Result<Vec<Replacement>, DockerError> {
        let replacements = Replacement::read(self.summaries().await?.iter().flat_map(|held| Record::listed(&self.project, held)));
        Ok(replacements.into_iter().filter(|replacement| replacement.records().any(|record| record.is_own)).collect())
    }
}

impl Observation {
    pub fn replacing(&self) -> BTreeSet<String> {
        let replacements = Replacement::read(self.containers.iter().filter_map(|container| Record::inspected(&self.project, container)));
        let replacing = replacements.iter().flat_map(Replacement::records).map(|record| record.id.as_str()).collect::<BTreeSet<_>>();
        self.containers.iter().filter(|container| replacing.contains(container.id.as_str())).map(|container| container.name.clone()).collect()
    }
}
