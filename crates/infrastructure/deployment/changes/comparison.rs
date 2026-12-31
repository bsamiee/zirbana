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
    pub(crate) fn present(value: Option<impl Serialize>) -> Self { value.map(|value| json!(value)).into() }

    pub(crate) fn known(value: Option<impl Serialize>) -> Self { value.map_or(Self::Unknown, |value| json!(value).into()) }

    fn member(&self, name: &str) -> Self {
        match self {
            Self::Unknown | Self::Absent => self.clone(),
            Self::Value(value) => value.get(name).cloned().map_or(Self::Absent, Self::Value),
        }
    }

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
    pub(crate) fn of(field: impl Into<String>, declared: impl Serialize, recorded: impl Serialize, observed: impl Serialize) -> Option<Self> {
        Self::compared(field, [json!(declared), json!(recorded), json!(observed)].map(|value| Reading::known(Some(value).filter(|value| !value.is_null()))))
    }

    pub(crate) fn compared(field: impl Into<String>, [declared, recorded, observed]: [Reading; 3]) -> Option<Self> {
        (declared.differs(&recorded) || recorded.differs(&observed) || declared.differs(&observed)).then(|| Self { name: field.into(), declared, recorded, observed })
    }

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

pub(crate) fn fields(field: &str, readings: [Reading; 3]) -> Vec<Field> {
    let values = readings.iter().filter_map(|reading| if let Reading::Value(value) = reading { Some(value.as_object()) } else { None });
    let members = values.collect::<Option<Vec<_>>>().into_iter().flatten().flat_map(serde_json::Map::keys).cloned().collect::<BTreeSet<_>>();
    if members.is_empty() {
        return Field::compared(field, readings).into_iter().collect();
    }
    let nested = members.iter().flat_map(|member| fields(&format!("{field}.{member}"), readings.each_ref().map(|reading| reading.member(member))));
    nested.collect()
}
