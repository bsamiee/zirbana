use std::collections::{BTreeMap, BTreeSet};

use oci_spec::image::Digest;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana::registry::ImageRepository;
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Holder, Partition, Scope};

use super::releases::Progress;
use super::work::Infrastructure;
use super::{Basis, Snapshot};
use crate::DeploymentError;
use crate::errors::failure::report;

// --- [TYPES] ---------------------------------------------------------------------------

#[report(Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlannedImage {
    pub repository: ImageRepository,
    #[schemars(with = "String")]
    pub capture: Digest,
    #[schemars(with = "Option<String>")]
    pub image: Option<Digest> = None,
}

#[report(Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SavedPlan {
    pub saved: Holder,
    pub revision: Revision,
    pub(crate) fingerprint: Fingerprint,
    pub(crate) basis: Basis,
    pub images: BTreeMap<Name, PlannedImage> = BTreeMap::new(),
    pub releases: BTreeSet<Uuid> = BTreeSet::new(),
}

impl SavedPlan {
    pub(crate) async fn save(self, partition: &Partition, state: &Snapshot, stop: impl Future) -> Result<(), DeploymentError> {
        let (subject, holder) = (Address::from(Segment::Plan(self.revision.id)), self.saved.clone());
        let stale = state.plans.iter().filter(|(_, plan)| !plan.is_applicable(state)).map(|(address, _)| address.operation()).collect::<BTreeSet<_>>();
        let address = subject.operation();
        let saving = partition.claim_until::<Address, Snapshot>(Scope::write(stale.iter().chain([&address])), &holder, stop).await?.during(async |claim| {
            let saved = claim.update(|state| {
                stale.iter().for_each(|known| state.set(known.clone(), None));
                state.set(address, Some(Snapshot { plans: BTreeMap::from([(subject, self)]), ..Snapshot::default() }));
            });
            Ok(saved.await?)
        });
        saving.await
    }

    fn is_applicable(&self, state: &Snapshot) -> bool {
        match state.releases.progress(self.revision) {
            Progress::Applied(_) => false,
            Progress::Pending => true,
            Progress::Unstarted => !Basis::of(state, self.basis.scope.clone()).is_ok_and(|current| self.is_replaced(state, &current)),
        }
    }

    fn is_replaced(&self, state: &Snapshot, current: &Basis) -> bool {
        let awaits_rename = state.moving.is_empty() && self.basis.moves.keys().any(|former| current.parts.contains_key(former));
        !awaits_rename && self.basis.overtaken(state, current, |address| state.changed_by(address) == Some(self.fingerprint)).is_some()
    }
}

zirbana::Rewrite! { Infrastructure: SavedPlan }

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn applicable_plans(&self) -> impl Iterator<Item = &SavedPlan> { self.plans.values().filter(|plan| plan.is_applicable(self)) }
}
