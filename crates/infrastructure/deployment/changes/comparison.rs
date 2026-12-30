use core::fmt;
use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana::errors::grouped;
use zirbana::reference::Address;

use crate::definition::disclosure::disclosed;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", content = "value", rename_all = "camelCase")]
pub enum Reading {
    Unknown,
    Absent,
    Value(Value),
}

impl Reading {
    pub(crate) fn known(value: Option<impl Serialize>) -> Self { value.map_or(Self::Unknown, |value| json!(value).into()) }

    pub(crate) fn differs(&self, other: &Self) -> bool { *self != Self::Unknown && *other != Self::Unknown && self != other }
}

impl From<Value> for Reading {
    fn from(value: Value) -> Self { Self::Value(disclosed(value)) }
}

impl From<Option<Value>> for Reading {
    fn from(value: Option<Value>) -> Self { value.map_or(Self::Absent, Self::from) }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Field {
    #[serde(rename = "field")]
    pub name: String,
    pub declared: Reading,
    pub recorded: Reading,
    pub observed: Reading,
}

impl Field {
    pub(crate) fn compared(field: impl Into<String>, [declared, recorded, observed]: [Reading; 3]) -> Option<Self> {
        (declared.differs(&recorded) || recorded.differs(&observed) || declared.differs(&observed)).then(|| Self { name: field.into(), declared, recorded, observed })
    }

    #[must_use]
    pub fn is_drifted(&self) -> bool { self.recorded.differs(&self.observed) }
}

impl fmt::Display for Field {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, declared, recorded, observed } = self;
        write!(out, "{name}: recorded {recorded}, observed {observed}, declared {declared}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Difference {
    pub address: Address,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub fields: Vec<Field>,
}

impl Difference {
    pub(crate) fn of(address: Address, subject: Option<String>, fields: impl IntoIterator<Item = Field>) -> Option<Self> {
        let fields = fields.into_iter().collect::<Vec<_>>();
        (!fields.is_empty()).then_some(Self { address, subject, fields })
    }

    pub(crate) fn coalesced(readings: Vec<Self>) -> impl Iterator<Item = Self> {
        let readings = readings.into_iter().map(|Self { address, subject, fields }| ((address, subject), fields));
        grouped::<_, _, Vec<_>>(readings).into_iter().map(|((address, subject), mut fields)| {
            fields.sort_by(|left, right| left.name.cmp(&right.name));
            fields.dedup();
            Self { address, subject, fields }
        })
    }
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

pub(crate) fn fields(field: &str, values: [Option<&Value>; 3]) -> Vec<Field> {
    let nested = values.into_iter().flatten().all(Value::is_object);
    let keys = values.into_iter().flatten().filter_map(Value::as_object).flat_map(serde_json::Map::keys).collect::<BTreeSet<_>>();
    match keys.first() {
        Some(_) if nested => keys
            .into_iter()
            .flat_map(|key| {
                let field = if field.is_empty() { key.clone() } else { format!("{field}.{key}") };
                fields(&field, values.map(|value| value.and_then(|value| value.get(key))))
            })
            .collect(),
        _ => Field::compared(field, values.map(|value| Reading::from(value.cloned()))).into_iter().collect(),
    }
}
