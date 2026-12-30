use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEBTreeSet;
use serde_json::Value;
use zirbana_provisioning::graph::{DataEffect, Interruption};

use super::comparison::{Field, Reading};
use crate::state::work::observed::Observed;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ObservedState {
    Absent,
    Current,
    Differs(NEBTreeSet<String>),
    Unread(String),
}

impl From<BTreeSet<String>> for ObservedState {
    fn from(fields: BTreeSet<String>) -> Self { NEBTreeSet::try_from_set(fields).map_or(Self::Current, Self::Differs) }
}

#[derive(Debug, Clone)]
pub(crate) struct ResourceObservation {
    pub state: ObservedState,
    pub effects: Option<(Interruption, DataEffect)> = None,
    pub fields: BTreeMap<Option<String>, Vec<Field>> = BTreeMap::new(),
    pub observed: Option<Observed> = None,
}

impl From<ObservedState> for ResourceObservation {
    fn from(state: ObservedState) -> Self { Self { state, .. } }
}

impl ResourceObservation {
    pub(crate) fn lost(state: ObservedState) -> Self {
        let present = || Reading::from(Value::Bool(true));
        let loss = Field::compared("resource", [present(), present(), Reading::Absent]);
        Self { fields: BTreeMap::from([(None, loss.into_iter().collect())]), ..state.into() }
    }

    pub(crate) const fn unread(reason: String) -> Self { Self { state: ObservedState::Unread(reason), effects: Some((Interruption::Unknown, DataEffect::Unknown)), .. } }

    pub(crate) fn reviewed(&self) -> Option<Observed> {
        match &self.state {
            ObservedState::Unread(reason) => Some(Observed::unread(reason)),
            ObservedState::Absent | ObservedState::Current | ObservedState::Differs(_) => self.observed.clone(),
        }
    }
}
