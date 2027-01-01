use core::fmt;
use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::{Value, json};
use zirbana::resource::postgres::Structure;
use zirbana_accounts::ObjectReference;
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::{DataEffect, Interruption};

use crate::FailureClass;
use crate::definition::disclosure::disclosed;
use crate::errors::failure::report;
use crate::state::work::observed::{self, Observed};

// --- [TYPES] ---------------------------------------------------------------------------

#[report(Clone, PartialEq, Eq)]
#[serde(tag = "state", content = "value")]
pub enum Reading {
    Unknown,
    Absent,
    Value(Value),
}

impl Reading {
    pub(crate) fn present(value: Option<impl Serialize>) -> Self { value.map(|value| json!(value)).into() }
    pub(crate) fn known(value: Option<impl Serialize>) -> Self { value.map_or(Self::Unknown, |value| json!(value).into()) }

    pub(crate) fn differs(&self, other: &Self) -> bool { *self != Self::Unknown && *other != Self::Unknown && self != other }

    fn member(&self, name: &str) -> Self {
        match self {
            Self::Unknown | Self::Absent => self.clone(),
            Self::Value(value) => value.get(name).cloned().map_or(Self::Absent, Self::Value),
        }
    }
}

impl fmt::Display for Reading {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => out.write_str("unknown"),
            Self::Absent => out.write_str("absent"),
            Self::Value(value) => write!(out, "{value}"),
        }
    }
}

impl From<Value> for Reading {
    fn from(value: Value) -> Self { Self::Value(disclosed(value)) }
}

impl From<Option<Value>> for Reading {
    fn from(value: Option<Value>) -> Self { value.map_or(Self::Absent, Self::from) }
}

#[report(Clone, PartialEq, Eq)]
pub struct Field {
    pub subject: Option<String> = None,
    #[serde(rename = "field")]
    pub name: String,
    pub declared: Reading,
    pub recorded: Reading,
    pub observed: Reading,
}

impl Field {
    pub(crate) fn of(field: impl Into<String>, declared: impl Serialize, recorded: impl Serialize, observed: impl Serialize) -> Option<Self> {
        Self::compared(field, [json!(declared), json!(recorded), json!(observed)].map(|value| Reading::known(Some(value).filter(|value| !value.is_null()))))
    }

    pub(crate) fn compared(field: impl Into<String>, [declared, recorded, observed]: [Reading; 3]) -> Option<Self> {
        (declared.differs(&recorded) || recorded.differs(&observed) || declared.differs(&observed)).then(|| Self { name: field.into(), declared, recorded, observed, .. })
    }

    pub fn is_drifted(&self) -> bool { self.recorded.differs(&self.observed) }

    pub(crate) fn about(self, subject: impl fmt::Display) -> Self { Self { subject: Some(subject.to_string()), ..self } }
}

impl fmt::Display for Field {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, declared, recorded, observed, .. } = self;
        write!(out, "{name}: recorded {recorded}, observed {observed}, declared {declared}")
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ResourceObservation {
    pub state: ObservedState,
    pub class: FailureClass = FailureClass::Unavailable,
    pub effects: Option<(Interruption, DataEffect)> = None,
    pub fields: Vec<Field> = Vec::new(),
    pub observed: Option<Observed> = None,
}

impl ResourceObservation {
    pub(crate) fn compared(fields: impl IntoIterator<Item = Field>) -> Self {
        let fields = fields.into_iter().collect::<Vec<_>>();
        Self::from(ObservedState::from(fields.iter().map(|field| field.name.clone()).collect::<BTreeSet<_>>())).with_fields(fields)
    }

    pub(crate) fn of_database(state: ObservedState, database: observed::Database) -> Self {
        Self { observed: (database != observed::Database::default()).then_some(Observed::Database(database)), ..state.into() }
    }

    pub(crate) fn lost(state: ObservedState) -> Self {
        let present = || Reading::from(Value::Bool(true));
        Self::from(state).with_fields(Field::compared("resource", [present(), present(), Reading::Absent]))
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

    pub(crate) fn refused(self, refusal: Option<String>) -> Self {
        let class = refusal.as_ref().map_or(self.class, |_| FailureClass::Refused);
        Self { state: refusal.map_or(self.state, ObservedState::Unread), class, ..self }
    }

    pub(crate) fn with_effects(self, structure: Option<&Structure>, is_upgraded: bool) -> Self {
        let schema = self.observed.as_ref().and_then(Observed::schema);
        let (interruption, data) = schema.map_or((Interruption::None, DataEffect::Retained), |schema| schema.effects(structure));
        Self { effects: Some((if is_upgraded { Interruption::Unknown } else { interruption }, data)), ..self }
    }

    pub(crate) fn with_fields(self, fields: impl IntoIterator<Item = Field>) -> Self { Self { fields: fields.into_iter().collect(), ..self } }
}

impl From<ObservedState> for ResourceObservation {
    fn from(state: ObservedState) -> Self { Self { state, .. } }
}

impl From<Result<BTreeSet<String>, String>> for ResourceObservation {
    fn from(reviewed: Result<BTreeSet<String>, String>) -> Self { Self { state: reviewed.into(), class: FailureClass::Refused, .. } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn private_readings<T: PartialEq>(declared: Option<&T>, recorded: Option<&T>, missing: Reading, observed: Option<&T>, absent: Reading) -> [Reading; 3] {
    let label = |value: &T| match Some(value) {
        current if current == declared => Value::from("declared"),
        prior if prior == recorded => Value::from("recorded"),
        _ => Value::from("changed"),
    };
    [declared.map(label).into(), recorded.map_or(missing, |value| label(value).into()), observed.map_or(absent, |value| label(value).into())]
}

pub(crate) fn fields(field: &str, readings: [Reading; 3]) -> Vec<Field> {
    let values = readings.iter().filter_map(|reading| if let Reading::Value(value) = reading { Some(value.as_object()) } else { None });
    let members = values.collect::<Option<Vec<_>>>().into_iter().flatten().flat_map(serde_json::Map::keys).cloned().collect::<BTreeSet<_>>();
    if members.is_empty() {
        return Field::compared(field, readings).into_iter().collect();
    }
    let nested = members.iter().flat_map(|member| fields(&format!("{field}.{member}"), readings.each_ref().map(|reading| reading.member(member))));
    nested.collect()
}
