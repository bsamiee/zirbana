use std::collections::{BTreeMap, BTreeSet};

use oci_spec::image::Digest;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana::app::source::ImageDigest;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana::registry::ImageRepository;
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Holder, Partition, Scope};

use super::release::BuildInputs;
use super::releases::Progress;
use super::work::Infrastructure;
use super::{Basis, Snapshot};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlannedImage {
    pub repository: ImageRepository,
    #[schemars(with = "String")]
    pub capture: Digest,
    #[schemars(with = "Option<String>")]
    pub image: Option<Digest>,
}

impl PlannedImage {
    pub(crate) fn copied(ImageDigest { reference, digest }: &ImageDigest, BuildInputs { capture, .. }: &BuildInputs) -> Option<Self> {
        let repository = format!("{}/{}", reference.registry(), reference.repository()).parse().ok()?;
        Some(Self { repository, capture: capture.clone(), image: Some(digest.clone()) })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SavedPlan {
    pub saved: Holder,
    pub revision: Revision,
    pub(crate) fingerprint: Fingerprint,
    pub(crate) basis: Basis,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub images: BTreeMap<Name, PlannedImage>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub releases: BTreeSet<Uuid>,
}

zirbana::Rewrite! { Infrastructure: SavedPlan }

impl SavedPlan {
    pub(crate) async fn save(self, partition: &Partition, state: &Snapshot, stop: impl Future) -> Result<(), DeploymentError> {
        let (subject, holder) = (Address::from(Segment::Plan(self.revision.id)), self.saved.clone());
        let stale = state.plans.iter().filter(|(_, plan)| !plan.is_applicable(state)).map(|(address, _)| address.operation()).collect::<BTreeSet<_>>();
        let address = subject.operation();
        let claim = partition.claim_until::<Address, Snapshot>(Scope::write(stale.iter().chain([&address])), &holder, stop).await?;
        let saving = claim.update(|draft| {
            stale.iter().try_for_each(|known| draft.set(known.clone(), None))?;
            draft.set(address, Some(Snapshot { plans: BTreeMap::from([(subject, self)]), ..Snapshot::default() }))
        });
        let saved = saving.await.map_err(DeploymentError::from);
        DeploymentError::cleaned(saved, claim.release().await.map_err(DeploymentError::from))
    }

    fn is_applicable(&self, state: &Snapshot) -> bool {
        match state.releases.progress(self.revision) {
            Progress::Applied(_) => false,
            Progress::Pending => true,
            Progress::Unstarted => !Basis::of(state, self.basis.scope.clone()).is_ok_and(|current| self.is_replaced(state, &current)),
        }
    }

    fn is_replaced(&self, state: &Snapshot, current: &Basis) -> bool {
        let is_foreign = |address: &Address| state.changed_by(address) != Some(self.fingerprint);
        let awaits_rename = state.moving.is_empty() && self.basis.moves.keys().any(|former| current.parts.contains_key(former));
        !awaits_rename && (state.unreviewed_move(&self.basis.moves).is_some() || self.basis.changed(current).any(is_foreign))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn applicable_plans(&self) -> impl Iterator<Item = &SavedPlan> { self.plans.values().filter(|plan| plan.is_applicable(self)) }
}

// --- [SCOPES]

pub(crate) fn saving_scope() -> Scope { Scope::default().reading([Address::from(Segment::Artifacts).operation()]) }

pub(crate) fn removal_scope() -> Scope {
    let artifacts = Address::from(Segment::Artifacts);
    Scope::write([artifacts.operation(), artifacts])
}
