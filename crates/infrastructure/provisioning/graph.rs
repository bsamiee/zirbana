use core::any::type_name;
use core::fmt::{self, Debug, Display};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::SignedDuration;
use petgraph::algo::tarjan_scc;
use petgraph::stable_graph::StableDiGraph;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::record::Record;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EFFECTS]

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

// --- [VALUES]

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

    pub fn require(&mut self, by: &impl Display, basis: Option<Uuid>) {
        if self.action == Action::Check {
            (self.action, self.reason, self.basis, self.recorded) = (Action::Update, Reason::Required(by.to_string()), basis, true);
        }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address: Clone + Debug + Display + Ord, Work> Graph<Address, Work> {
    pub fn new<'record>(changes: impl IntoIterator<Item = Change<Address, Work>>, records: impl IntoIterator<Item = (&'record Address, &'record Record<Address>)>) -> Result<Self, Invalid<Address>>
    where Address: 'record {
        let mut known = changes.into_iter().try_fold(BTreeMap::new(), |mut known, change| match known.try_insert(change.address.clone(), change) {
            Ok(_) => Ok(known),
            Err(repeated) => Err(Invalid::Repeated(repeated.value.address)),
        })?;
        let standing = records.into_iter().filter_map(|(address, record)| Some((address, record.standing.as_ref()?))).collect::<BTreeMap<_, _>>();
        let disposed = known.values().find(|change| matches!(change.action, Action::Replace | Action::Remove) && standing.get(&change.address).is_some_and(|held| held.protected));
        disposed.map_or(Ok(()), |change| Err(Invalid::Protected(change.address.clone())))?;
        let consumers = standing.into_iter().flat_map(|(consumer, held)| held.dependencies.iter().map(move |needed| (needed, consumer)));
        let released = consumers.filter(|&(needed, _)| known.get(needed).is_some_and(|change| change.action == Action::Remove)).map(|(removed, consumer)| match known.get(consumer) {
            Some(change) if change.action == Action::Remove || !change.needs().contains(removed) => Ok((removed, consumer)),
            _ => Err(Invalid::Stranded { removed: removed.clone(), consumer: consumer.clone() }),
        });
        let released = released.collect::<Result<Vec<_>, _>>()?;
        released.into_iter().for_each(|(removed, consumer)| known.get_mut(removed).into_iter().for_each(|change| _ = change.dependencies.insert(consumer.clone())));

        let mut graph = StableDiGraph::<_, ()>::with_capacity(known.len(), 0);
        let nodes = known.into_iter().map(|(address, change)| (address, graph.add_node(change))).collect::<BTreeMap<_, _>>();
        let edges = nodes.iter().flat_map(|(address, &node)| {
            let needed = |needs: &Address| nodes.get(needs).copied().ok_or_else(|| Invalid::Missing { change: address.clone(), needs: needs.clone() });
            let earlier = graph[node].after.iter().filter_map(|earlier| nodes.get(earlier)).map(move |&earlier| Ok((node, earlier)));
            graph[node].needs().into_iter().map(move |needs| needed(needs).map(|needed| (node, needed))).chain(earlier)
        });
        let edges = edges.collect::<Result<Vec<_>, _>>()?;
        graph.node_weights().try_for_each(|Change { address, inputs, .. }| {
            let undeclared =
                inputs.iter().find(|(_, Input { producer, name, r#type })| nodes.get(producer).and_then(|&node| graph[node].outputs.get(name)).is_none_or(|output| output.r#type != *r#type));
            undeclared.map_or(Ok(()), |(input, _)| Err(Invalid::Undeclared { change: address.clone(), input: input.clone() }))
        })?;
        edges.into_iter().for_each(|(node, needed)| _ = graph.add_edge(node, needed, ()));
        let components = tarjan_scc(&graph);
        let cycles = components.iter().filter(|members| members.iter().any(|&node| members.len() > 1 || graph.contains_edge(node, node)));
        let cycles = cycles.map(|members| members.iter().map(|&node| graph[node].address.clone()).collect()).collect::<Vec<_>>();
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
        self.iter().fold(BTreeMap::new(), |mut waits, change| {
            let earlier = change.needs().into_iter().chain(&change.after).filter_map(|earlier| Some((earlier, self.iter().find(|held| held.address == *earlier)?)));
            let nearest = earlier.flat_map(|(address, held)| if held.action.is_change() { BTreeSet::from([address]) } else { waits.get(address).cloned().unwrap_or_default() }).collect();
            waits.insert(&change.address, nearest);
            waits
        })
    }
}

impl<Address: PartialEq, Work: Serialize> Graph<Address, Work> {
    #[must_use]
    pub fn carries(&self, address: &Address, record: &Record<Address>) -> bool {
        self.iter().filter(|change| change.address == *address).any(|change| serde_json::to_value(&change.work).is_ok_and(|work| record.answer(change, &work, None).is_ok()))
    }
}

impl<Address, Work> Graph<Address, Work> {
    pub fn changes(&self) -> impl DoubleEndedIterator<Item = &Change<Address, Work>> { self.iter().filter(|change| change.action.is_change()) }

    #[must_use]
    pub fn cost(&self) -> Option<Vec<Charge>> {
        let charges = self.changes().map(|change| change.cost.as_ref()).collect::<Option<Vec<_>>>()?;
        let totals = charges.into_iter().flatten().fold(BTreeMap::<_, Decimal>::new(), |mut totals, Charge { amount, currency, per }| {
            *totals.entry((currency, per)).or_default() += amount;
            totals
        });
        Some(totals.into_iter().map(|((currency, per), amount)| Charge { amount, currency: currency.clone(), per: per.clone() }).collect())
    }
}

impl<Address: Clone + Debug + Display + Ord, Work> TryFrom<Vec<Change<Address, Work>>> for Graph<Address, Work> {
    type Error = Invalid<Address>;

    fn try_from(changes: Vec<Change<Address, Work>>) -> Result<Self, Self::Error> { Self::new(changes, []) }
}

impl Display for Charge {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} {}", self.amount, self.currency)?;
        self.per.iter().try_for_each(|unit| write!(out, " per {unit}"))
    }
}

impl<Address: Display, Work: Serialize> Display for Change<Address, Work> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { address, action, reason, work, inputs, observed, scope, interruption, data, cost, .. } = self;
        write!(out, "{action} {address}")?;
        scope.iter().try_for_each(|scope| write!(out, " in {scope}"))?;
        writeln!(out, ", as {reason}")?;
        let seen = |name: &str| observed.as_ref().is_some_and(|observed| observed.get(name).is_some());
        match serde_json::to_value(work) {
            Ok(Value::Null) => Ok(()),
            Ok(Value::Object(fields)) => fields.iter().filter(|(name, value)| is_stated(value) && !seen(name)).try_for_each(|(name, value)| writeln!(out, "  {name}: {value}")),
            Ok(value) => writeln!(out, "  {value}"),
            Err(error) => writeln!(out, "  its work cannot be recorded: {error}"),
        }?;
        observed.iter().try_for_each(|observed| nested(out, observed, 2))?;
        inputs.iter().try_for_each(|(name, input)| writeln!(out, "  {name}: {input}"))?;
        writeln!(out, "  interruption: {interruption}, data: {data}, cost: {}", priced(cost.as_deref()))
    }
}

impl<Address: Display + Ord, Work: Serialize> Display for Graph<Address, Work> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let waits = self.waits();
        self.changes().try_for_each(|change| {
            write!(out, "{change}")?;
            let earlier = waits.get(&change.address).filter(|earlier| !earlier.is_empty());
            earlier.map_or(Ok(()), |earlier| writeln!(out, "  after: {}", earlier.iter().format(", ")))
        })?;
        match self.changes().next() {
            None => writeln!(out, "nothing to change"),
            Some(_) => writeln!(out, "total cost: {}", priced(self.cost().as_deref())),
        }
    }
}

fn is_stated(value: &Value) -> bool { !(value.is_null() || value.as_array().is_some_and(Vec::is_empty) || value.as_object().is_some_and(serde_json::Map::is_empty)) }

fn nested(out: &mut fmt::Formatter<'_>, value: &Value, depth: usize) -> fmt::Result {
    let within = |text: &str| text.trim_end().replace('\n', &format!("\n{:1$}", "", depth + 2));
    match value {
        Value::Object(fields) => fields.iter().filter(|(_, held)| is_stated(held)).try_for_each(|(name, held)| match held {
            Value::Object(_) | Value::Array(_) => {
                writeln!(out, "{:depth$}{name}:", "")?;
                nested(out, held, depth + 2)
            }
            Value::String(text) => writeln!(out, "{:depth$}{name}: {}", "", within(text)),
            plain => writeln!(out, "{:depth$}{name}: {plain}", ""),
        }),
        Value::Array(items) => items.iter().try_for_each(|item| nested(out, item, depth)),
        Value::String(text) => writeln!(out, "{:depth$}{}", "", within(text)),
        plain => writeln!(out, "{:depth$}{plain}", ""),
    }
}

fn priced(charges: Option<&[Charge]>) -> impl Display {
    fmt::from_fn(move |out| match charges {
        None => out.write_str("unknown"),
        Some([]) => out.write_str("none"),
        Some(charges) => write!(out, "{}", charges.iter().format(", ")),
    })
}
