use core::fmt::{self, Debug, Display};
use core::iter::once;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use jiff::SignedDuration;
use petgraph::{algo::kosaraju_scc, graph::DiGraph};
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::record::Record;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACTIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Interruption {
    None,
    Queries,
    Connections,
    Service,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Charge {
    #[schemars(with = "String")]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[display("`{name}` of {producer}")]
pub struct Input<Address> {
    pub producer: Address,
    pub name: String,
    pub output: Output,
}

impl<Address> Input<Address> {
    #[must_use]
    pub fn of<T: JsonSchema>(producer: Address, name: impl Into<String>) -> Self { Self { producer, name: name.into(), output: Output::of::<T>() } }

    #[must_use]
    pub fn secret(producer: Address, name: impl Into<String>) -> Self { Self { producer, name: name.into(), output: Output::Secret } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "visibility", rename_all = "camelCase", deny_unknown_fields)]
pub enum Output {
    Public { schema: Cow<'static, str> },
    Secret,
}

impl Output {
    #[must_use]
    pub fn of<T: JsonSchema>() -> Self { Self::Public { schema: T::schema_id() } }
}

// --- [CHANGES]

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for every address")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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
    #[schemars(with = "Option<String>")]
    pub within: Option<SignedDuration> = None,
    pub interruption: Interruption = Interruption::Unknown,
    pub data: DataEffect = DataEffect::Unknown,
    pub cost: Option<Vec<Charge>> = None,
}

impl<Address: Ord, Work> Change<Address, Work> {
    pub(crate) fn required(&self) -> impl Iterator<Item = &Address> { self.dependencies.iter().chain(self.inputs.values().map(|input| &input.producer)) }

    fn prerequisites(&self) -> impl Iterator<Item = &Address> { self.required().chain(&self.part_of) }

    #[must_use]
    pub fn needs(&self) -> BTreeSet<&Address> { self.prerequisites().collect() }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Deref, derive_more::IntoIterator, schemars::JsonSchema)]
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
            Some(change) if change.action == Action::Remove || change.recorded && change.action.is_change() && !change.prerequisites().any(|needed| needed == removed) => Ok((removed, consumer)),
            _ => Err(Invalid::Stranded { removed: removed.clone(), consumer: consumer.clone() }),
        });
        let released = released.collect::<Result<Vec<_>, _>>()?;
        released.into_iter().for_each(|(removed, consumer)| by_address.get_mut(removed).into_iter().for_each(|change| _ = change.dependencies.insert(consumer.clone())));

        let missing = by_address.iter().find_map(|(address, change)| Some((address, change.prerequisites().filter(|needed| !by_address.contains_key(*needed)).min()?)));
        missing.map_or(Ok(()), |(address, needs)| Err(Invalid::Missing { change: address.clone(), needs: needs.clone() }))?;
        let is_undeclared = |(_, Input { producer, name, output }): &(&String, &Input<Address>)| by_address.get(producer).and_then(|made| made.outputs.get(name)) != Some(output);
        let undeclared = by_address.iter().find_map(|(address, change)| Some((address, change.inputs.iter().find(is_undeclared)?.0)));
        undeclared.map_or(Ok(()), |(address, input)| Err(Invalid::Undeclared { change: address.clone(), input: input.clone() }))?;

        let mut graph = DiGraph::<_, ()>::with_capacity(by_address.len(), 0);
        let nodes = by_address.keys().map(|address| (address, graph.add_node(address))).collect::<BTreeMap<_, _>>();
        let edges = by_address
            .values()
            .zip(nodes.values())
            .flat_map(|(change, &node)| change.needs().into_iter().chain(&change.after).rev().filter_map(|earlier| nodes.get(earlier)).map(move |&earlier| (earlier, node)));
        edges.for_each(|(earlier, node)| _ = graph.add_edge(earlier, node, ()));
        let components = kosaraju_scc(&graph);
        let cycles = components
            .iter()
            .rev()
            .filter(|members| members.len() > 1 || members.first().is_some_and(|&node| graph.contains_edge(node, node)))
            .map(|members| members.iter().map(|&node| graph[node].clone()).collect())
            .collect::<Vec<_>>();
        cycles.is_empty().ok_or(Invalid::Cycles(cycles))?;
        let mut ordered = by_address.into_values().map(Some).collect_vec();
        Ok(Self(components.into_iter().rev().flatten().filter_map(|node| ordered.get_mut(node.index())?.take()).collect()))
    }

    #[must_use]
    pub fn select(mut self, chosen: impl Fn(&Change<Address, Work>) -> bool) -> (Self, BTreeSet<Address>) {
        let mut included = BTreeSet::new();
        self.iter().rev().for_each(|change| {
            let selected = chosen(change) || included.contains(&change.address);
            included.extend(selected.then(|| change.prerequisites().chain([&change.address]).cloned()).into_iter().flatten());
        });
        let mut affected = BTreeSet::new();
        self.0.retain(|change| {
            let selected = included.contains(&change.address);
            let reached = !selected && change.prerequisites().any(|needed| included.contains(needed) || affected.contains(needed));
            affected.extend(reached.then(|| change.address.clone()));
            selected
        });
        (self, affected)
    }
}

impl<Address: Ord, Work> Graph<Address, Work> {
    #[must_use]
    pub fn waits(&self) -> BTreeMap<&Address, BTreeSet<&Address>> {
        let changing = self.changes().map(|change| &change.address).collect::<BTreeSet<_>>();
        let mut waits = BTreeMap::<&Address, BTreeSet<&Address>>::new();
        self.iter().for_each(|change| {
            let nearest = change
                .prerequisites()
                .chain(&change.after)
                .flat_map(|earlier| match changing.get(earlier) {
                    Some(&address) => Either::Left(once(address)),
                    None => Either::Right(waits.get(earlier).into_iter().flatten().copied()),
                })
                .collect();
            waits.insert(&change.address, nearest);
        });
        waits
    }
}

impl<Address: Ord, Work: Serialize> Graph<Address, Work> {
    #[must_use]
    pub fn carries(&self, release: Uuid, address: &Address, record: &Record<Address>) -> bool {
        self.iter().find(|change| change.recorded && &change.address == address).is_some_and(|change| {
            record.current().is_some_and(|request| {
                request.release == Some(release)
                    && request.protected == change.protected
                    && request.dependencies.iter().eq(change.needs())
                    && serde_json::to_value(&change.work).is_ok_and(|work| request.matches(change, &work))
            })
        })
    }
}

impl<Address, Work> Graph<Address, Work> {
    pub fn changes(&self) -> impl DoubleEndedIterator<Item = &Change<Address, Work>> { self.iter().filter(|change| change.action.is_change()) }

    #[must_use]
    pub fn cost(&self) -> Option<Vec<Charge>> {
        let mut totals = BTreeMap::<_, Decimal>::new();
        self.changes().try_for_each(|change| {
            change.cost.as_ref()?.iter().try_for_each(|Charge { amount, currency, per }| {
                let total = totals.entry((currency, per)).or_default();
                total.checked_add(*amount).map(|sum| *total = sum)
            })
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
