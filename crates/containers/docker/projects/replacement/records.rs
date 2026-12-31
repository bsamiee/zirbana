use core::iter;
use std::collections::{BTreeSet, HashMap};

use bollard::models::ContainerSummary;
use futures::future::OptionFuture;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Handover, Replacement, Stage};
use crate::client::ProjectClient;
use crate::containers::{Container, names, specification::ContainerSpec};
use crate::errors::{DockerError, decode};
use crate::ownership::{Label, Project};
use crate::projects::Observation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display, strum::EnumString)]
#[strum(serialize_all = "kebab-case")]
pub(super) enum Role {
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
pub(super) struct Receipt {
    pub(super) transaction: Uuid,
    pub(super) position: usize,
    pub(super) keeps_predecessor: bool,
    pub(super) predecessor: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) renews: Vec<String>,
}

impl Receipt {
    pub(super) fn read(project: &Project, labels: &HashMap<String, String>) -> Option<Self> {
        decode("replacement of a container", project.namespace.value(Some(labels), Label::Replacement)?.as_bytes()).ok()
    }
}

#[derive(Debug)]
pub(in crate::projects) struct Record {
    transaction: Uuid,
    pub(in crate::projects) id: String,
    pub(in crate::projects) name: String,
    pub(super) role: Role,
    pub(super) position: usize,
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

    pub(super) fn renews(&self) -> impl Iterator<Item = &String> { self.receipt.iter().flat_map(|receipt| &receipt.renews) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn aside_prefix(project: &Project) -> String { format!("{}.", project.namespace.key(Label::Replacement)) }

pub(super) fn is_aside(project: &Project, name: &str) -> bool { name.starts_with(&aside_prefix(project)) }

pub(super) fn aside_name(project: &Project, transaction: Uuid, role: Role, position: usize, name: &str) -> String {
    format!("{}{}.{role}.{position}.{name}", aside_prefix(project), transaction.simple())
}

impl Project {
    pub fn runs_currently(&self, container: &ContainerSummary) -> bool { names(container).any(|name| self.is_current(container.labels.as_ref(), name)) }

    pub(crate) fn is_current(&self, labels: Option<&HashMap<String, String>>, name: &str) -> bool { self.owns(labels) && !is_aside(self, name) }
}

// --- [READING]

impl Replacement {
    pub(in crate::projects) fn read<'held>(project: &'held Project, listed: impl IntoIterator<Item = &'held ContainerSummary>) -> Vec<Self> {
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

    pub(in crate::projects) fn concerns(&self, spec: &ContainerSpec) -> bool { self.records().any(|record| spec.names().any(|name| *name == record.name)) }
}

impl ProjectClient {
    pub async fn current(&self, id: &str) -> Result<Option<Container>, DockerError> {
        let held = self.container(id).await?;
        if held.is_some() {
            return Ok(held);
        }
        let listed = self.summaries().await?;
        let is_copy = |record: &Record| record.is_own && record.role != Role::Incoming && record.renews().any(|former| former == id);
        let copy = Record::among(&self.project, &listed).find(is_copy);
        OptionFuture::from(copy.map(async |copy| self.container(&copy.id).await)).await.unwrap_or(Ok(None))
    }

    pub(super) async fn read_replacements(&self) -> Result<Vec<Replacement>, DockerError> {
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
