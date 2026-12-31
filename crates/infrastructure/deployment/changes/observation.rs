use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use zirbana::resource::postgres::Structure;
use zirbana_accounts::ObjectReference;
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::{DataEffect, Interruption};

use super::comparison::{Field, Reading};
use crate::FailureClass;
use crate::state::work::observed::{self, Observed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct ResourceObservation {
    pub state: ObservedState,
    pub class: FailureClass = FailureClass::Unavailable,
    pub effects: Option<(Interruption, DataEffect)> = None,
    pub fields: BTreeMap<Option<String>, Vec<Field>> = BTreeMap::new(),
    pub observed: Option<Observed> = None,
}

impl From<ObservedState> for ResourceObservation {
    fn from(state: ObservedState) -> Self { Self { state, .. } }
}

impl From<Result<BTreeSet<String>, String>> for ResourceObservation {
    fn from(reviewed: Result<BTreeSet<String>, String>) -> Self { Self { state: reviewed.into(), class: FailureClass::Refused, .. } }
}

impl ResourceObservation {
    pub(crate) fn compared(fields: impl IntoIterator<Item = Field>) -> Self {
        let fields = fields.into_iter().collect::<Vec<_>>();
        Self::from(ObservedState::from(fields.iter().map(|field| field.name.clone()).collect::<BTreeSet<_>>())).with_fields(fields)
    }

    pub(crate) fn refused(self, refusal: Option<String>) -> Self {
        let class = refusal.as_ref().map_or(self.class, |_| FailureClass::Refused);
        Self { state: refusal.map_or(self.state, ObservedState::Unread), class, ..self }
    }

    pub(crate) fn of_database(state: ObservedState, database: observed::Database) -> Self {
        Self { observed: (database != observed::Database::default()).then_some(Observed::Database(database)), ..state.into() }
    }

    pub(crate) fn with_effects(self, structure: Option<&Structure>, is_upgraded: bool) -> Self {
        let schema = self.observed.as_ref().and_then(Observed::schema);
        let (interruption, data) = schema.map_or((Interruption::None, DataEffect::Retained), |schema| schema.effects(structure));
        Self { effects: Some((if is_upgraded { Interruption::Unknown } else { interruption }, data)), ..self }
    }

    pub(crate) fn with_fields(self, fields: impl IntoIterator<Item = Field>) -> Self { Self { fields: [(None, fields.into_iter().collect())].into(), ..self } }

    pub(crate) fn lost(state: ObservedState) -> Self {
        let present = || Reading::from(Value::Bool(true));
        let loss = Field::compared("resource", [present(), present(), Reading::Absent]);
        Self { fields: BTreeMap::from([(None, loss.into_iter().collect())]), ..state.into() }
    }

    pub(crate) fn absent(recorded: Option<&ObjectReference>, declared: Option<&str>) -> Self {
        let recorded = recorded.map(|object| format!("{} is gone at its supplier. Once its declaration is out, `destroy` drops its record", object.identity.id));
        let gone = recorded.or_else(|| declared.map(|id| format!("{id} is gone at its supplier")));
        gone.map_or_else(|| ObservedState::Absent.into(), |reason| Self::lost(ObservedState::Unread(reason)))
    }

    pub(crate) const fn unread(reason: String) -> Self { Self { state: ObservedState::Unread(reason), effects: Some((Interruption::Unknown, DataEffect::Unknown)), .. } }

    pub(crate) fn reviewed(&self) -> Option<Observed> {
        match &self.state {
            ObservedState::Unread(reason) => Some(Observed::unread(reason)),
            ObservedState::Absent | ObservedState::Current | ObservedState::Differs(_) => self.observed.clone(),
        }
    }
}
