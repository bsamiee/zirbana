use core::any::type_name;
use core::fmt::{self, Debug, Display};
use core::iter::once;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use jiff::SignedDuration;
use petgraph::{algo::tarjan_scc, stable_graph::StableDiGraph};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::record::Record;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACTIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Action {
    Keep,
    Check,
    Create,
    Read,
    Adopt,
    Update,
    Replace,
    Remove,
    Run,
}

impl Action {
    #[must_use]
    pub const fn is_change(self) -> bool { !matches!(self, Self::Keep | Self::Check) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Reason {
    #[display("it does not exist")]
    Missing,
    #[display("nothing records it here")]
    Unrecorded,
    #[display("the declaration changed {}", _0.iter().join(", "))]
    Declared(BTreeSet<String>),
    #[display("{} changed outside the recorded requests", _0.iter().join(", "))]
    Drifted(BTreeSet<String>),
    #[display("nothing declares it")]
    Undeclared,
    #[display("a recorded request is unfinished")]
    Unfinished,
    #[display("{_0} requires it")]
    Required(String),
    #[display("its adoption {_0}")]
    Adopted(String),
    #[display("it is stopped")]
    Stopped,
    #[display("it was requested")]
    Requested,
    #[display("it stands as declared")]
    Standing,
}

// --- [IMPACTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Interruption {
    None,
    Queries,
    Connections,
    Service,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum DataEffect {
    None,
    Retained,
    Copied,
    Rewritten,
    Deleted,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Charge {
    pub amount: Decimal,
    pub currency: String,
    pub per: Option<String>,
}

impl Display for Charge {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} {}", self.amount, self.currency)?;
        self.per.iter().try_for_each(|unit| write!(out, " per {unit}"))
    }
}

// --- [INPUTS_AND_OUTPUTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("`{name}` of {producer}")]
pub struct Input<Address> {
    pub producer: Address,
    pub name: String,
    pub r#type: Cow<'static, str>,
}

impl<Address> Input<Address> {
    #[must_use]
    pub fn of<T>(producer: Address, name: impl Into<String>) -> Self { Self { producer, name: name.into(), r#type: type_name::<T>().into() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub r#type: Cow<'static, str>,
    pub secret: bool,
}

impl Output {
    #[must_use]
    pub fn of<T>() -> Self { Self { r#type: type_name::<T>().into(), secret: false } }

    #[must_use]
    pub fn secret() -> Self { Self { secret: true, ..Self::of::<secrecy::SecretString>() } }
}

// --- [CHANGES]

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for every address")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, bound(deserialize = "Address: Ord + Deserialize<'de>, Work: Deserialize<'de>"))]
pub struct Change<Address, Work = ()> {
    pub address: Address,
    pub action: Action,
    pub reason: Reason,
    pub work: Work,
    pub dependencies: BTreeSet<Address> = BTreeSet::new(),
    pub after: BTreeSet<Address> = BTreeSet::new(),
    pub part_of: Option<Address> = None,
    pub inputs: BTreeMap<String, Input<Address>> = BTreeMap::new(),
    pub outputs: BTreeMap<String, Output> = BTreeMap::new(),
    pub basis: Option<Uuid> = None,
    pub observed: Option<Value> = None,
    pub scope: Option<String> = None,
    pub protected: bool = false,
    pub recorded: bool = true,
    pub within: Option<SignedDuration> = None,
    pub interruption: Interruption = Interruption::Unknown,
    pub data: DataEffect = DataEffect::Unknown,
    pub cost: Option<Vec<Charge>> = None,
}

impl<Address: Ord, Work> Change<Address, Work> {
    #[must_use]
    pub fn needs(&self) -> BTreeSet<&Address> { self.dependencies.iter().chain(&self.part_of).chain(self.inputs.values().map(|input| &input.producer)).collect() }
}

impl<Address: Display, Work: Serialize> Display for Change<Address, Work> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { address, action, reason, work, inputs, observed, scope, interruption, data, cost, .. } = self;
        write!(out, "{action} {address}")?;
        scope.iter().try_for_each(|scope| write!(out, " in {scope}"))?;
        writeln!(out, ", as {reason}")?;
        let has_observation = |name: &str| observed.as_ref().is_some_and(|observed| observed.get(name).is_some());
        match serde_json::to_value(work) {
            Ok(Value::Null) => Ok(()),
            Ok(Value::Object(fields)) => fields.iter().filter(|(name, value)| has_content(value) && !has_observation(name)).try_for_each(|(name, value)| writeln!(out, "  {name}: {value}")),
            Ok(value) => writeln!(out, "  {value}"),
            Err(error) => writeln!(out, "  its work cannot be recorded: {error}"),
        }?;
        observed.iter().try_for_each(|observed| write_observation(out, observed, 2))?;
        inputs.iter().try_for_each(|(name, input)| writeln!(out, "  {name}: {input}"))?;
        writeln!(out, "  interruption: {interruption}, data: {data}, cost: {}", display_charges(cost.as_deref()))
    }
}

// --- [GRAPHS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Deref, derive_more::IntoIterator)]
#[serde(
    try_from = "Vec<Change<Address, Work>>",
    bound(serialize = "Address: Serialize, Work: Serialize", deserialize = "Address: Clone + Debug + Display + Ord + Deserialize<'de>, Work: Deserialize<'de>")
)]
pub struct Graph<Address, Work = ()>(#[deref(forward)] pub(crate) Vec<Change<Address, Work>>);

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Invalid<Address> {
    #[error("{0} is changed twice")]
    Repeated(Address),
    #[error("{0} is protected. Apply a change that clears its protection before replacing or removing it")]
    Protected(Address),
    #[error("{change} needs {needs}, which is not in the graph")]
    Missing { change: Address, needs: Address },
    #[error("input `{input}` of {change} expects an output that its producer does not declare")]
    Undeclared { change: Address, input: String },
    #[error("{removed} cannot be removed while {consumer} depends on it")]
    Stranded { removed: Address, consumer: Address },
    #[error("changes wait on each other: {}", _0.iter().map(|members| members.iter().join(", ")).join("; "))]
    Cycles(Vec<BTreeSet<Address>>),
}

impl<Address: Clone + Debug + Display + Ord, Work> Graph<Address, Work> {
    pub fn new<'record>(changes: impl IntoIterator<Item = Change<Address, Work>>, records: impl IntoIterator<Item = (&'record Address, &'record Record<Address>)>) -> Result<Self, Invalid<Address>>
    where Address: 'record {
        let mut changes = changes.into_iter().map(|change| Change { basis: change.basis.filter(|_| change.recorded), ..change });
        let mut by_address = changes.try_fold(BTreeMap::new(), |mut by_address, change| match by_address.try_insert(change.address.clone(), change) {
            Ok(_) => Ok(by_address),
            Err(repeated) => Err(Invalid::Repeated(repeated.value.address)),
        })?;
        let records = records.into_iter().collect::<BTreeMap<_, _>>();
        let disposed = by_address.values().find(|change| matches!(change.action, Action::Replace | Action::Remove) && records.get(&change.address).is_some_and(|record| record.is_protected()));
        disposed.map_or(Ok(()), |change| Err(Invalid::Protected(change.address.clone())))?;
        let consumers = records.into_iter().flat_map(|(consumer, record)| record.live().flat_map(|request| &request.dependencies).map(move |needed| (needed, consumer)));
        let released = consumers.filter(|&(needed, _)| by_address.get(needed).is_some_and(|change| change.action == Action::Remove)).map(|(removed, consumer)| match by_address.get(consumer) {
            Some(change) if change.action == Action::Remove || change.action != Action::Keep && !change.needs().contains(removed) => Ok((removed, consumer)),
            _ => Err(Invalid::Stranded { removed: removed.clone(), consumer: consumer.clone() }),
        });
        let released = released.collect::<Result<Vec<_>, _>>()?;
        released.into_iter().for_each(|(removed, consumer)| by_address.get_mut(removed).into_iter().for_each(|change| _ = change.dependencies.insert(consumer.clone())));

        let missing = by_address.iter().find_map(|(address, change)| Some((address, change.needs().into_iter().find(|needed| !by_address.contains_key(*needed))?)));
        missing.map_or(Ok(()), |(address, needs)| Err(Invalid::Missing { change: address.clone(), needs: needs.clone() }))?;
        let is_undeclared =
            |(_, Input { producer, name, r#type }): &(&String, &Input<Address>)| by_address.get(producer).and_then(|made| made.outputs.get(name)).is_none_or(|output| output.r#type != *r#type);
        let undeclared = by_address.iter().find_map(|(address, change)| Some((address, change.inputs.iter().find(is_undeclared)?.0)));
        undeclared.map_or(Ok(()), |(address, input)| Err(Invalid::Undeclared { change: address.clone(), input: input.clone() }))?;

        let mut graph = StableDiGraph::<_, ()>::with_capacity(by_address.len(), 0);
        let nodes = by_address.into_iter().map(|(address, change)| (address, graph.add_node(change))).collect::<BTreeMap<_, _>>();
        let edges = nodes.values().flat_map(|&node| graph[node].needs().into_iter().chain(&graph[node].after).filter_map(|earlier| nodes.get(earlier)).map(move |&earlier| (node, earlier)));
        edges.collect::<Vec<_>>().into_iter().for_each(|(node, earlier)| _ = graph.add_edge(node, earlier, ()));
        let components = tarjan_scc(&graph);
        let cycles = components
            .iter()
            .filter(|members| members.len() > 1 || members.first().is_some_and(|&node| graph.contains_edge(node, node)))
            .map(|members| members.iter().map(|&node| graph[node].address.clone()).collect())
            .collect::<Vec<_>>();
        cycles.is_empty().ok_or(Invalid::Cycles(cycles))?;
        Ok(Self(components.into_iter().flatten().filter_map(|node| graph.remove_node(node)).collect()))
    }

    #[must_use]
    pub fn select(self, chosen: impl Fn(&Change<Address, Work>) -> bool) -> (Self, BTreeSet<Address>) {
        let included = self.iter().rev().fold(BTreeSet::new(), |mut included, change| {
            let is_selected = chosen(change) || included.contains(&change.address);
            included.extend(is_selected.then(|| change.needs().into_iter().chain([&change.address]).cloned()).into_iter().flatten());
            included
        });
        let affected = self.iter().filter(|change| !included.contains(&change.address)).fold(BTreeSet::new(), |mut affected, change| {
            let is_affected = change.needs().into_iter().any(|needed| included.contains(needed) || affected.contains(needed));
            affected.extend(is_affected.then(|| change.address.clone()));
            affected
        });
        (Self(self.0.into_iter().filter(|change| included.contains(&change.address)).collect()), affected)
    }
}

impl<Address: Ord, Work> Graph<Address, Work> {
    #[must_use]
    pub fn waits(&self) -> BTreeMap<&Address, BTreeSet<&Address>> {
        let by_address = self.iter().map(|change| (&change.address, change)).collect::<BTreeMap<_, _>>();
        self.iter().fold(BTreeMap::new(), |mut waits, change| {
            let earlier = change.needs().into_iter().chain(&change.after).filter_map(|earlier| by_address.get(earlier));
            let nearest =
                earlier.flat_map(
                    |dependency| {
                        if dependency.action.is_change() { Either::Left(once(&dependency.address)) } else { Either::Right(waits.get(&dependency.address).into_iter().flatten().copied()) }
                    },
                );
            let nearest = nearest.collect::<BTreeSet<_>>();
            waits.insert(&change.address, nearest);
            waits
        })
    }
}

impl<Address: Clone + PartialEq, Work: Serialize> Graph<Address, Work> {
    #[must_use]
    pub fn carries(&self, address: &Address, record: &Record<Address>) -> bool {
        self.iter().find(|change| change.address == *address).is_some_and(|change| serde_json::to_value(&change.work).is_ok_and(|work| record.matching_request(change, &work, None).is_ok()))
    }
}

impl<Address, Work> Graph<Address, Work> {
    pub fn changes(&self) -> impl DoubleEndedIterator<Item = &Change<Address, Work>> { self.iter().filter(|change| change.action.is_change()) }

    #[must_use]
    pub fn cost(&self) -> Option<Vec<Charge>> {
        let totals = self.changes().try_fold(BTreeMap::<_, Decimal>::new(), |mut totals, change| {
            change.cost.as_ref()?.iter().for_each(|Charge { amount, currency, per }| *totals.entry((currency, per)).or_default() += amount);
            Some(totals)
        })?;
        Some(totals.into_iter().map(|((currency, per), amount)| Charge { amount, currency: currency.clone(), per: per.clone() }).collect())
    }
}

impl<Address: Clone + Debug + Display + Ord, Work> TryFrom<Vec<Change<Address, Work>>> for Graph<Address, Work> {
    type Error = Invalid<Address>;

    fn try_from(changes: Vec<Change<Address, Work>>) -> Result<Self, Self::Error> { Self::new(changes, []) }
}

impl<Address: Display + Ord, Work: Serialize> Display for Graph<Address, Work> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut changes = self.changes().peekable();
        if changes.peek().is_none() {
            return writeln!(out, "nothing to change");
        }
        let waits = self.waits();
        changes.try_for_each(|change| {
            write!(out, "{change}")?;
            let earlier = waits.get(&change.address).filter(|earlier| !earlier.is_empty());
            earlier.map_or(Ok(()), |earlier| writeln!(out, "  after: {}", earlier.iter().format(", ")))
        })?;
        writeln!(out, "total cost: {}", display_charges(self.cost().as_deref()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn has_content(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Array(values) => !values.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        Value::Bool(_) | Value::Number(_) | Value::String(_) => true,
    }
}

fn write_observation(out: &mut fmt::Formatter<'_>, value: &Value, depth: usize) -> fmt::Result {
    let within = |text: &str| text.trim_end().replace('\n', &format!("\n{:1$}", "", depth + 2));
    match value {
        Value::Object(fields) => fields.iter().filter(|(_, held)| has_content(held)).try_for_each(|(name, held)| match held {
            Value::Object(_) | Value::Array(_) => {
                writeln!(out, "{:depth$}{name}:", "")?;
                write_observation(out, held, depth + 2)
            }
            Value::String(text) => writeln!(out, "{:depth$}{name}: {}", "", within(text)),
            plain => writeln!(out, "{:depth$}{name}: {plain}", ""),
        }),
        Value::Array(items) => items.iter().try_for_each(|item| write_observation(out, item, depth)),
        Value::String(text) => writeln!(out, "{:depth$}{}", "", within(text)),
        plain => writeln!(out, "{:depth$}{plain}", ""),
    }
}

fn display_charges(charges: Option<&[Charge]>) -> impl Display {
    fmt::from_fn(move |out| match charges {
        None => out.write_str("unknown"),
        Some([]) => out.write_str("none"),
        Some(charges) => write!(out, "{}", charges.iter().format(", ")),
    })
}
