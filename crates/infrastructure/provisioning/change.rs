use core::fmt;
use core::iter::Sum;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::SignedDuration;
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [IDENTITY]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Action {
    Build,
    Create,
    Adopt,
    Capture,
    Update,
    Replace,
    Resize,
    Grow,
    Attach,
    Detach,
    Assign,
    Move,
    Start,
    Stop,
    Run,
    Publish,
    Drain,
    Backup,
    Restore,
    Retain,
    Retire,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{action} {address}")]
pub struct Key<Address> {
    pub address: Address,
    pub action: Action,
}

// --- [VALUES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Input<Address> {
    Known(Value),
    Output { producer: Key<Address>, name: String, r#type: Cow<'static, str> },
}

impl<Address> Input<Address> {
    pub fn known(value: &impl Serialize) -> Result<Self, serde_json::Error> { serde_json::to_value(value).map(Self::Known) }

    #[must_use]
    pub fn output<T: JsonSchema>(producer: Key<Address>, name: impl Into<String>) -> Self { Self::Output { producer, name: name.into(), r#type: T::schema_name() } }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub r#type: Cow<'static, str>,
    pub secret: bool,
}

impl Output {
    #[must_use]
    pub fn of<T: JsonSchema>() -> Self { Self { r#type: T::schema_name(), secret: false } }

    #[must_use]
    pub fn secret() -> Self { Self { secret: true, ..Self::of::<String>() } }
}

// --- [EVIDENCE]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Prior {
    Absent,
    Present(Value),
}

impl Prior {
    pub fn of(found: Option<&impl Serialize>) -> Result<Self, serde_json::Error> { found.map_or(Ok(Self::Absent), |found| serde_json::to_value(found).map(Self::Present)) }
}

impl From<Prior> for Option<Value> {
    fn from(prior: Prior) -> Self {
        match prior {
            Prior::Absent => None,
            Prior::Present(observed) => Some(observed),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Basis {
    pub request: Option<Uuid>,
    pub observed: Option<Prior>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Reason {
    #[display("it does not exist")]
    Missing,
    #[display("the declaration changed {}", _0.iter().join(", "))]
    Declared(BTreeSet<String>),
    #[display("{} changed outside the recorded operations", _0.iter().join(", "))]
    Drifted(BTreeSet<String>),
    #[display("nothing declares it")]
    Undeclared,
    #[display("a recorded request is unfinished")]
    Unfinished,
    #[display("{_0} requires it")]
    Required(String),
    #[display("it was requested")]
    Requested,
}

// --- [EFFECTS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Interruption {
    #[display("none")]
    None,
    #[display("open connections close")]
    Connections,
    #[display("the service stops during the change")]
    Service,
    #[default]
    #[display("unknown")]
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum DataEffect {
    #[display("none")]
    None,
    #[display("retained")]
    Retained,
    #[display("copied")]
    Copied,
    #[display("rewritten")]
    Rewritten,
    #[display("deleted")]
    Deleted,
    #[default]
    #[display("unknown")]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Charge {
    pub amount: Decimal,
    pub currency: String,
    pub per: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Cost {
    Priced(Vec<Charge>),
    #[default]
    Unknown,
}

impl<'cost> Sum<&'cost Self> for Cost {
    fn sum<I: Iterator<Item = &'cost Self>>(costs: I) -> Self {
        let priced = costs.map(|cost| match cost {
            Self::Priced(charges) => Some(charges),
            Self::Unknown => None,
        });
        priced.collect::<Option<Vec<_>>>().map_or(Self::Unknown, |charges| {
            let totals = charges.into_iter().flatten().map(|charge| ((&charge.currency, &charge.per), charge.amount)).into_grouping_map().sum();
            let totals = totals.into_iter().sorted_unstable_by_key(|&(unit, _)| unit);
            Self::Priced(totals.map(|((currency, per), amount)| Charge { amount, currency: currency.clone(), per: per.clone() }).collect())
        })
    }
}

// --- [CHANGE]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, bound(deserialize = "Address: Ord + Deserialize<'de>"))]
pub struct Change<Address> {
    pub address: Address,
    pub action: Action,
    pub reason: Reason,
    pub dependencies: BTreeSet<Key<Address>>,
    pub inputs: BTreeMap<String, Input<Address>>,
    pub outputs: BTreeMap<String, Output>,
    pub basis: Basis,
    pub account: Option<String>,
    pub protected: bool,
    pub within: Option<SignedDuration>,
    pub interruption: Interruption,
    pub data: DataEffect,
    pub cost: Cost,
}

impl<Address: Clone> Change<Address> {
    #[must_use]
    pub fn new(address: Address, action: Action, reason: Reason) -> Self {
        Self {
            address,
            action,
            reason,
            dependencies: BTreeSet::new(),
            inputs: BTreeMap::new(),
            outputs: BTreeMap::new(),
            basis: Basis::default(),
            account: None,
            protected: false,
            within: None,
            interruption: Interruption::default(),
            data: DataEffect::default(),
            cost: Cost::default(),
        }
    }

    #[must_use]
    pub fn key(&self) -> Key<Address> { Key { address: self.address.clone(), action: self.action } }
}

impl<Address: Ord> Change<Address> {
    #[must_use]
    pub fn needs(&self) -> BTreeSet<&Key<Address>> {
        let producers = self.inputs.values().filter_map(|input| match input {
            Input::Output { producer, .. } => Some(producer),
            Input::Known(_) => None,
        });
        self.dependencies.iter().chain(producers).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn differences(expected: &Value, observed: &Value) -> BTreeSet<String> {
    match (expected, observed) {
        (Value::Object(held), Value::Object(live)) => {
            let fields = held.keys().chain(live.keys()).map(|name| (name, differences(held.get(name).unwrap_or(&Value::Null), live.get(name).unwrap_or(&Value::Null))));
            fields.flat_map(|(name, nested)| nested.into_iter().map(move |path| if path.is_empty() { name.clone() } else { format!("{name}.{path}") })).collect()
        }
        _ => (expected != observed).then(String::new).into_iter().collect(),
    }
}

impl fmt::Display for Charge {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} {}", self.amount, self.currency)?;
        self.per.iter().try_for_each(|unit| write!(out, " per {unit}"))
    }
}

impl fmt::Display for Cost {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Priced(charges) if charges.is_empty() => out.write_str("none"),
            Self::Priced(charges) => write!(out, "{}", charges.iter().format(", ")),
            Self::Unknown => out.write_str("unknown"),
        }
    }
}

impl<Address: fmt::Display> fmt::Display for Input<Address> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Known(value) => write!(out, "{value}"),
            Self::Output { producer, name, r#type } => write!(out, "`{name}` ({type}) from {producer}"),
        }
    }
}

impl<Address: fmt::Display> fmt::Display for Change<Address> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { address, action, reason, inputs, interruption, data, cost, .. } = self;
        writeln!(out, "{action} {address}, as {reason}")?;
        inputs.iter().try_for_each(|(name, input)| writeln!(out, "  {name}: {input}"))?;
        writeln!(out, "  interruption: {interruption}, data: {data}, cost: {cost}")
    }
}
