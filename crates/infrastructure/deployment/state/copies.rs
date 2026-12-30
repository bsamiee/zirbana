use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::reference::{Address, RecordedName};

use super::Snapshot;
use super::checkouts::BranchedDatabase;
use super::work::continuity::Cleared;
use super::work::{Rewrite, Work};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Rewrite, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum DataCopy {
    Awaited {
        resources: BTreeSet<Address>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        former: Option<PublishedCopy>,
    },
    Published(PublishedCopy),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Rewrite, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PublishedCopy {
    pub resources: BTreeMap<Address, CopiedResource>,
    #[schemars(with = "Option<String>")]
    pub schedules: Option<Timestamp>,
    #[schemars(with = "Option<String>")]
    pub expires: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Rewrite, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CopiedResource {
    pub source: CopySource,
    #[schemars(with = "String")]
    pub captured: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleared: Option<Cleared>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Rewrite, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum CopySource {
    Checkout(String),
    #[display("archive {archive} of {name}")]
    Environment {
        name: RecordedName,
        archive: Uuid,
    },
    #[display("archive {archive} of {name}, on a branch of {server}")]
    Branch {
        name: RecordedName,
        archive: Uuid,
        server: String,
    },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl DataCopy {
    #[must_use]
    pub const fn published(&self) -> Option<&PublishedCopy> {
        match self {
            Self::Awaited { former, .. } => former.as_ref(),
            Self::Published(published) => Some(published),
        }
    }
}

impl Snapshot {
    pub(crate) const fn awaited(&self) -> &BTreeSet<Address> {
        match &self.copy {
            Some(DataCopy::Awaited { resources, .. }) => resources,
            Some(DataCopy::Published(_)) | None => const { &BTreeSet::new() },
        }
    }

    pub(crate) fn branched_databases(&self) -> impl Iterator<Item = (&Address, &BranchedDatabase)> {
        let copied = self.copy.as_ref().and_then(DataCopy::published).map(|copy| &copy.resources);
        let is_current = move |owner: &Address| copied.and_then(|copied| copied.get(owner)).is_some_and(|copied| matches!(copied.source, CopySource::Branch { .. }));
        self.checkout.iter().flat_map(|checkout| &checkout.databases).filter(move |&(owner, _)| is_current(owner))
    }

    pub(crate) const fn schedules_from(&self) -> Option<Timestamp> {
        match &self.copy {
            None => Some(Timestamp::MIN),
            Some(DataCopy::Awaited { .. }) => None,
            Some(DataCopy::Published(published)) => published.schedules,
        }
    }

    pub(crate) const fn runs_queue_schedules(&self) -> Option<bool> {
        match &self.copy {
            Some(DataCopy::Published(published)) => Some(published.schedules.is_some()),
            Some(DataCopy::Awaited { .. }) | None => None,
        }
    }

    pub(crate) fn await_copy(&mut self, resources: BTreeSet<Address>) -> BTreeSet<Address> {
        let abandoned = self.awaited() - &resources;
        let former = self.copy.take().and_then(|copy| copy.published().cloned());
        self.copy = if resources.is_empty() { former.map(DataCopy::Published) } else { Some(DataCopy::Awaited { resources, former }) };
        abandoned
    }

    pub(crate) fn start_schedules(&mut self, from: Timestamp) {
        match &mut self.copy {
            Some(DataCopy::Published(published) | DataCopy::Awaited { former: Some(published), .. }) => _ = published.schedules.get_or_insert(from),
            Some(DataCopy::Awaited { former: None, .. }) | None => (),
        }
        let open = self.records.values_mut().filter_map(|record| record.latest.as_mut()).filter(|request| request.outcome.is_none());
        open.for_each(|request| {
            if let Work::Load(load) = &mut request.work {
                _ = load.published.schedules.get_or_insert(from);
            }
        });
    }

    pub(crate) fn abandon_copy(&mut self, emptied: &BTreeSet<Address>) {
        let resources = self.awaited() | emptied;
        let former = self.copy.take().and_then(|copy| copy.published().cloned());
        let former = former.map(|former| PublishedCopy { resources: former.resources.into_iter().filter(|(owner, _)| !emptied.contains(owner)).collect(), ..former });
        let former = former.filter(|copy| !copy.resources.is_empty());
        self.copy = if resources.is_empty() { former.map(DataCopy::Published) } else { Some(DataCopy::Awaited { resources, former }) };
    }

    pub(crate) fn publish_copy(&mut self, published: PublishedCopy) {
        let former = self.copy.take().and_then(|copy| copy.published().cloned());
        let remaining = former.filter(|former| former.resources.keys().any(|owner| !published.resources.contains_key(owner)));
        self.copy = Some(DataCopy::Published(match remaining {
            None => published,
            Some(former) => PublishedCopy {
                resources: former.resources.into_iter().chain(published.resources).collect(),
                schedules: former.schedules.or(published.schedules),
                expires: published.expires.or(former.expires),
            },
        }));
    }
}
