use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, RecordedName};
use zirbana_provisioning::record::Record;

use super::Snapshot;
use super::record::Instance;
use super::work::continuity::Cleared;
use super::work::{Work, stored};

// --- [TYPES] ---------------------------------------------------------------------------

#[stored(schemars::JsonSchema)]
pub struct DataCopy {
    pub resources: BTreeMap<Address, CopiedResource>,
    #[schemars(with = "Option<String>")]
    pub schedules: Option<Timestamp>,
    #[schemars(with = "Option<String>")]
    pub expires: Option<Timestamp>,
}

#[stored(schemars::JsonSchema)]
pub struct CopiedResource {
    pub source: CopySource,
    #[schemars(with = "String")]
    pub captured: Timestamp,
    pub cleared: Option<Cleared> = None,
}

#[stored(derive_more::Display, schemars::JsonSchema)]
pub enum CopySource {
    Checkout(String),
    #[display("archive {archive} of {name}")]
    Environment {
        name: RecordedName,
        archive: Uuid,
    },
    #[display("archive {archive} of {name}, on a branch of {server}{}", expires.map_or_default(|expires| format!(" that its supplier ends on {expires}")))]
    Branch {
        name: RecordedName,
        archive: Uuid,
        server: String,
        #[schemars(with = "Option<String>")]
        expires: Option<Timestamp>,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct Original<'plan> {
    pub document: &'plan Document,
    pub environment: &'plan Name,
    pub schedules: bool,
    pub expires: Timestamp,
}

impl Original<'_> {
    pub(crate) fn copied(self, archive: Uuid, captured: Timestamp) -> CopiedResource {
        CopiedResource { source: CopySource::Environment { name: self.environment.clone().into(), archive }, captured, cleared: None }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn is_filled(&self) -> bool { self.awaited.is_empty() && (self.copy.is_some() || self.services.instances.values().any(Instance::keeps_data)) }

    pub(crate) fn branched_databases(&self) -> impl Iterator<Item = (&Address, (&str, &RecordedName), Option<Timestamp>)> {
        self.copy.iter().flat_map(|copy| &copy.resources).filter_map(move |(owner, copied)| {
            let CopySource::Branch { name, expires, .. } = &copied.source else { return None };
            Some((owner, (self.checkout.as_ref()?.databases.get(owner)?.as_str(), name), *expires))
        })
    }

    pub(crate) fn schedules_from(&self) -> Option<Timestamp> { if self.awaited.is_empty() { self.copy.as_ref().map_or(Some(Timestamp::MIN), |copy| copy.schedules) } else { None } }
    pub(crate) fn runs_queue_schedules(&self) -> Option<bool> { self.copy.as_ref().filter(|_| self.awaited.is_empty()).map(|copy| copy.schedules.is_some()) }

    pub(crate) fn start_schedules(&mut self, from: Timestamp) {
        let loading = self.records.values_mut().filter_map(Record::open_mut).filter_map(|request| if let Work::Load(load) = &mut request.work { Some(&mut load.published) } else { None });
        self.copy.iter_mut().chain(loading).for_each(|copy| _ = copy.schedules.get_or_insert(from));
    }

    pub(crate) fn publish_copy(&mut self, published: DataCopy) {
        self.awaited.retain(|owner| !published.resources.contains_key(owner));
        let former = self.copy.take().filter(|former| former.resources.keys().any(|owner| !published.resources.contains_key(owner)));
        self.copy = Some(match former {
            None => published,
            Some(former) => DataCopy {
                resources: former.resources.into_iter().chain(published.resources).collect(),
                schedules: former.schedules.or(published.schedules),
                expires: published.expires.or(former.expires),
            },
        });
    }

    pub(crate) fn abandon_copy(&mut self, emptied: BTreeSet<Address>) {
        self.copy = self.copy.take().and_then(|copy| {
            let resources = copy.resources.into_iter().filter(|(owner, _)| !emptied.contains(owner)).collect::<BTreeMap<_, _>>();
            (!resources.is_empty()).then_some(DataCopy { resources, ..copy })
        });
        self.awaited.extend(emptied);
    }
}
